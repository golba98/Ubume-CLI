//! Replays the workspace guard against the reference (`parity/core/workspace_base_guard.ts`):
//! diagnostic paths, dependency paths, containment, reference extraction, guard messages and
//! the dangerous-command check over a seeded corpus of hostile text and roots.

use serde::Deserialize;
use serde_json::Value;
use ubume_core::workspace::workspace_guard::{
    PathReferenceContext, contains_directory_navigation_command, extract_explicit_path_references,
    find_outside_workspace_paths, format_skipped_dependency_path,
    get_prompt_workspace_guard_message, get_shell_workspace_guard_message,
    is_dangerous_shell_command, is_path_inside_allowed_roots, is_path_inside_workspace,
    is_skipped_external_dependency_path, normalize_diagnostic_path, resolve_workspace_path,
};
use ubume_core::workspace::workspace_root::normalize_workspace_root;
use ubume_core::{Env, Host, Platform};
use ubume_testkit::{Report, load_golden};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TextCase {
    text: String,
    root: String,
    allowed: Vec<String>,
    normalized_root: String,
    references: Vec<String>,
    shell: Value,
    prompt: Value,
    prompt_message: Option<String>,
    shell_message: Option<String>,
    navigation: bool,
    dangerous: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PathCase {
    path: String,
    root: String,
    allowed: Vec<String>,
    diagnostic: String,
    skipped: bool,
    formatted: String,
    resolved: String,
    inside: bool,
    inside_allowed: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Golden {
    cwd: String,
    cases: Vec<TextCase>,
    path_cases: Vec<PathCase>,
}

#[test]
fn the_workspace_guard_matches_the_reference() {
    let golden: Golden = load_golden("core", "workspace_base_guard.json");
    let host = Host::new(
        Platform::Linux,
        Env::new(Platform::Linux),
        "/home/parity",
        &golden.cwd,
    );
    let mut report = Report::default();
    for (index, case) in golden.cases.iter().enumerate() {
        let what = |field: &str| {
            format!(
                "{field} of case {index}: {:?} in {:?} allowing {:?}",
                case.text, case.root, case.allowed
            )
        };
        report.check(
            || what("normalized root"),
            normalize_workspace_root(&case.root, &host),
            case.normalized_root.clone(),
        );
        report.check(
            || what("references"),
            extract_explicit_path_references(&case.text),
            case.references.clone(),
        );
        for (context, want) in [
            (PathReferenceContext::Shell, &case.shell),
            (PathReferenceContext::Prompt, &case.prompt),
        ] {
            let got =
                find_outside_workspace_paths(&case.text, &case.root, &case.allowed, context, &host);
            report.check(
                || what(&format!("{context:?} paths")),
                serde_json::to_value(&got).unwrap(),
                want.clone(),
            );
        }
        report.check(
            || what("prompt message"),
            get_prompt_workspace_guard_message(&case.text, &case.root, &case.allowed, &host),
            case.prompt_message.clone(),
        );
        report.check(
            || what("shell message"),
            get_shell_workspace_guard_message(&case.text, &case.root, &case.allowed, &host),
            case.shell_message.clone(),
        );
        report.check(
            || what("navigation"),
            contains_directory_navigation_command(&case.text),
            case.navigation,
        );
        report.check(
            || what("dangerous"),
            is_dangerous_shell_command(&case.text),
            case.dangerous,
        );
    }
    for (index, case) in golden.path_cases.iter().enumerate() {
        let what = |field: &str| {
            format!(
                "{field} of path case {index}: {:?} in {:?} allowing {:?}",
                case.path, case.root, case.allowed
            )
        };
        report.check(
            || what("diagnostic path"),
            normalize_diagnostic_path(&case.path),
            case.diagnostic.clone(),
        );
        report.check(
            || what("skipped"),
            is_skipped_external_dependency_path(&case.path),
            case.skipped,
        );
        report.check(
            || what("formatted"),
            format_skipped_dependency_path(&case.path),
            case.formatted.clone(),
        );
        report.check(
            || what("resolved"),
            resolve_workspace_path(&case.path, &case.root, &host),
            case.resolved.clone(),
        );
        report.check(
            || what("inside"),
            is_path_inside_workspace(&case.path, &case.root, &host),
            case.inside,
        );
        report.check(
            || what("inside allowed"),
            is_path_inside_allowed_roots(&case.path, &case.root, &case.allowed, &host),
            case.inside_allowed,
        );
    }
    report.finish("workspace guard");
}

// The cases of the reference's `workspaceGuard.test.ts`.

fn host() -> Host {
    Host::new(
        Platform::Linux,
        Env::new(Platform::Linux),
        "/home/user",
        "/home/user/project",
    )
}

fn windows_workspace() -> String {
    normalize_workspace_root(
        "C:/Users/Example/OneDrive/Desktop/3-Python/Programs/2-Personal/20-Tester",
        &host(),
    )
}

fn linux_workspace() -> String {
    normalize_workspace_root("/home/user/insta_bot", &host())
}

fn shell_paths(
    text: &str,
    root: &str,
) -> ubume_core::workspace::workspace_guard::OutsideWorkspacePaths {
    find_outside_workspace_paths(text, root, &[], PathReferenceContext::Shell, &host())
}

/// The reference's tests call `findOutsideWorkspacePaths` without a context, which lets
/// dependency paths through like a prompt does; the port has only the two contexts, and none of
/// these texts holds an incidental mention, so the prompt context stands in for "no context".
fn default_paths(
    text: &str,
    root: &str,
) -> ubume_core::workspace::workspace_guard::OutsideWorkspacePaths {
    find_outside_workspace_paths(text, root, &[], PathReferenceContext::Prompt, &host())
}

fn prompt_message(prompt: &str, root: &str) -> Option<String> {
    get_prompt_workspace_guard_message(prompt, root, &[], &host())
}

fn shell_message(command: &str, root: &str) -> Option<String> {
    get_shell_workspace_guard_message(command, root, &[], &host())
}

#[test]
fn allows_absolute_paths_inside_the_locked_workspace() {
    let found = shell_paths(
        "Please update C:\\Users\\Example\\OneDrive\\Desktop\\3-Python\\Programs\\2-Personal\\20-Tester\\src\\main.py",
        &windows_workspace(),
    );
    assert!(found.violations.is_empty());
}

#[test]
fn blocks_absolute_paths_outside_the_locked_workspace() {
    let found = shell_paths(
        "Please edit C:\\Users\\Example\\Desktop\\Other\\notes.txt",
        &windows_workspace(),
    );
    assert_eq!(found.violations.len(), 1);
    assert_eq!(
        found.violations[0].normalized_path,
        "C:\\Users\\Example\\Desktop\\Other\\notes.txt"
    );
}

#[test]
fn parses_quoted_windows_paths_with_spaces() {
    let found = shell_paths(
        "Use \"C:\\Users\\Example\\Desktop\\Other Folder\\notes file.txt\" instead",
        &windows_workspace(),
    );
    assert_eq!(found.violations.len(), 1);
    assert_eq!(
        found.violations[0].normalized_path,
        "C:\\Users\\Example\\Desktop\\Other Folder\\notes file.txt"
    );
}

#[test]
fn resolves_relative_paths_inside_the_workspace() {
    let root = windows_workspace();
    assert_eq!(
        resolve_workspace_path("src\\main.py", &root, &host()),
        "C:\\Users\\Example\\OneDrive\\Desktop\\3-Python\\Programs\\2-Personal\\20-Tester\\src\\main.py"
    );
    assert!(is_path_inside_workspace("src\\main.py", &root, &host()));
}

#[test]
fn blocks_explicit_relative_paths_that_escape_the_workspace() {
    let found = shell_paths("Edit ..\\outside.txt", &windows_workspace());
    assert_eq!(found.violations.len(), 1);
    assert_eq!(
        found.violations[0].normalized_path,
        "C:\\Users\\Example\\OneDrive\\Desktop\\3-Python\\Programs\\2-Personal\\outside.txt"
    );
}

#[test]
fn treats_same_path_drive_letter_case_differences_as_inside_the_workspace() {
    assert!(is_path_inside_workspace(
        "c:\\users\\Example\\onedrive\\desktop\\3-python\\programs\\2-personal\\20-tester\\src\\main.py",
        &windows_workspace(),
        &host(),
    ));
}

#[test]
fn allows_configured_writable_roots_outside_the_locked_workspace() {
    let root = windows_workspace();
    let extra = vec!["C:\\Users\\Example\\Desktop\\Allowed Root".to_string()];
    assert!(is_path_inside_allowed_roots(
        "C:\\Users\\Example\\Desktop\\Allowed Root\\notes.txt",
        &root,
        &extra,
        &host(),
    ));
    assert_eq!(
        get_prompt_workspace_guard_message(
            "Edit \"C:\\Users\\Example\\Desktop\\Allowed Root\\notes.txt\"",
            &root,
            &extra,
            &host(),
        ),
        None
    );
    assert_eq!(
        get_shell_workspace_guard_message(
            "type \"C:\\Users\\Example\\Desktop\\Allowed Root\\notes.txt\"",
            &root,
            &extra,
            &host(),
        ),
        None
    );
}

#[test]
fn still_blocks_paths_outside_the_workspace_and_configured_writable_roots() {
    let extra = vec!["C:\\Users\\Example\\Desktop\\Allowed Root".to_string()];
    let message = get_prompt_workspace_guard_message(
        "Edit C:\\Users\\Example\\Desktop\\Other\\notes.txt",
        &windows_workspace(),
        &extra,
        &host(),
    )
    .unwrap();
    assert!(message.contains("Allowed writable roots:"));
    assert!(message.contains("Allowed Root"));
}

#[test]
fn returns_a_prompt_guard_message_before_a_run_starts() {
    let message = prompt_message(
        "Edit C:\\Users\\Example\\Desktop\\Other\\notes.txt",
        &windows_workspace(),
    )
    .unwrap();
    assert!(message.contains("Run blocked"));
    assert!(message.contains("Locked workspace:"));
}

#[test]
fn blocks_directory_changing_shell_commands() {
    assert!(contains_directory_navigation_command("cd .."));
    assert!(contains_directory_navigation_command("Set-Location .."));
    assert!(contains_directory_navigation_command("pushd .."));
    let message = shell_message("cd ..", &windows_workspace()).unwrap();
    assert!(message.contains("Directory-changing commands"));
}

#[test]
fn blocks_shell_commands_that_reference_outside_absolute_paths() {
    let message = shell_message(
        "type C:\\Users\\Example\\Desktop\\Other\\notes.txt",
        &windows_workspace(),
    )
    .unwrap();
    assert!(message.contains("Outside path references:"));
}

#[test]
fn blocks_shell_commands_that_reference_escaping_relative_paths() {
    let message = shell_message("type ..\\outside.txt", &windows_workspace()).unwrap();
    assert!(message.contains("Outside path references:"));
}

#[test]
fn normalizes_diagnostic_file_paths_correctly() {
    assert_eq!(
        normalize_diagnostic_path("/home/user/project/src/main.rs:10:5"),
        "/home/user/project/src/main.rs"
    );
    assert_eq!(
        normalize_diagnostic_path("/home/user/project/src/main.rs:10"),
        "/home/user/project/src/main.rs"
    );
    assert_eq!(
        normalize_diagnostic_path("/home/user/project/src/main.rs"),
        "/home/user/project/src/main.rs"
    );
    assert_eq!(normalize_diagnostic_path("src/main.rs:22:9"), "src/main.rs");
    assert_eq!(
        normalize_diagnostic_path("C:\\Users\\me\\project\\src\\main.rs:12:5"),
        "C:\\Users\\me\\project\\src\\main.rs"
    );
}

#[test]
fn accepts_rust_relative_diagnostic_paths_inside_the_workspace() {
    let root = normalize_workspace_root("/home/user/project", &host());
    let found = shell_paths("error[E0308]\n  --> src/main.rs:49:22", &root);
    assert_eq!(
        normalize_diagnostic_path("src/main.rs:49:22"),
        "src/main.rs"
    );
    assert!(found.violations.is_empty());
}

#[test]
fn accepts_rust_absolute_diagnostic_paths_inside_the_workspace() {
    let root = normalize_workspace_root("/home/user/project", &host());
    let found = shell_paths(
        "error[E0308]\n  --> /home/user/project/src/main.rs:49:22",
        &root,
    );
    assert_eq!(
        normalize_diagnostic_path("/home/user/project/src/main.rs:49:22"),
        "/home/user/project/src/main.rs"
    );
    assert!(found.violations.is_empty());
}

#[test]
fn skips_cargo_registry_diagnostic_paths() {
    let dependency =
        "/home/user/.cargo/registry/src/index.crates.io-123/iced_widget/src/container.rs:109:12";
    assert_eq!(
        normalize_diagnostic_path(dependency),
        "/home/user/.cargo/registry/src/index.crates.io-123/iced_widget/src/container.rs"
    );
    assert!(is_skipped_external_dependency_path(dependency));
    let found = default_paths(dependency, "/home/user/project");
    assert!(found.violations.is_empty());
    assert_eq!(found.skipped_external_paths.len(), 1);
}

#[test]
fn does_not_trust_a_similarly_named_cargo_registry_directory() {
    assert_eq!(
        format_skipped_dependency_path(
            "/home/user/.cargo/registry/src/not-index.crates.io-123/iced_widget/src/container.rs:109:12"
        ),
        "container.rs:109:12"
    );
}

#[test]
fn skips_cargo_git_checkout_diagnostic_paths() {
    let dependency = "/home/user/.cargo/git/checkouts/example-123/src/lib.rs:10:5";
    assert_eq!(
        normalize_diagnostic_path(dependency),
        "/home/user/.cargo/git/checkouts/example-123/src/lib.rs"
    );
    assert!(is_skipped_external_dependency_path(dependency));
    let found = default_paths(dependency, "/home/user/project");
    assert!(found.violations.is_empty());
    assert_eq!(found.skipped_external_paths.len(), 1);
}

#[test]
fn skips_target_generated_diagnostic_paths_by_default() {
    let generated = "target/debug/build/example/out/generated.rs:10:5";
    assert!(is_skipped_external_dependency_path(generated));
    let found = default_paths(generated, "/home/user/project");
    assert!(found.violations.is_empty());
    assert_eq!(found.skipped_external_paths.len(), 1);
}

#[test]
fn skips_common_package_manager_and_cache_paths() {
    for external in [
        "/home/user/project/node_modules/pkg/index.js:1:1",
        "/home/user/.pnpm-store/v3/files/pkg/index.js:1:1",
        "/home/user/.npm/_cacache/tmp/file.js:1:1",
        "/home/user/.cache/tool/generated.rs:1:1",
    ] {
        assert!(is_skipped_external_dependency_path(external));
        let found = default_paths(external, "/home/user/project");
        assert!(found.violations.is_empty());
        assert_eq!(found.skipped_external_paths.len(), 1);
    }
}

#[test]
fn skips_dependency_paths_while_preserving_project_local_rust_diagnostics() {
    let root = normalize_workspace_root("/home/user/project", &host());
    let diagnostic = [
        "/home/user/.cargo/registry/src/index.crates.io-123/iced_widget/src/container.rs:109:12",
        "  --> src/main.rs:49:22",
    ]
    .join("\n");
    let found = default_paths(&diagnostic, &root);
    assert!(found.violations.is_empty());
    assert_eq!(found.skipped_external_paths.len(), 1);
    assert_eq!(
        extract_explicit_path_references(&diagnostic),
        [
            "/home/user/.cargo/registry/src/index.crates.io-123/iced_widget/src/container.rs:109:12",
            "src/main.rs:49:22",
        ]
    );
}

#[test]
fn formats_skipped_dependency_paths_cleanly() {
    assert_eq!(
        format_skipped_dependency_path(
            "/home/user/.cargo/registry/src/index.crates.io-123/iced_widget/src/container.rs"
        ),
        "iced_widget/src/container.rs"
    );
    assert_eq!(
        format_skipped_dependency_path("/home/user/.cargo/git/checkouts/example-123/src/lib.rs"),
        "example-123/src/lib.rs"
    );
    assert_eq!(
        format_skipped_dependency_path("/home/user/project/node_modules/pkg/index.js"),
        "index.js"
    );
}

#[test]
fn is_dangerous_shell_command_flags_destructive_commands_only() {
    for command in [
        "rm -rf build",
        "sudo apt install x",
        "dd if=a of=/dev/sda",
        "mkfs.ext4 /dev/sdb",
    ] {
        assert!(is_dangerous_shell_command(command), "{command}");
    }
    for command in ["ls -la", "rm notes.txt", "git status", "chmod 644 file"] {
        assert!(!is_dangerous_shell_command(command), "{command}");
    }
}

const INSTAGRAM_PLAN: &str = "## Files\n- `bot.py` - main entry point\n- `requirements.txt`\n- `README.md` - setup docs\n\n## Steps\n1. Create a fresh virtual environment in `./venv` (`python3 -m venv venv`).\n2. Implement `fetch_media()` in `bot.py` calling `GET /{ig-user-id}/media?fields=id,media_type,timestamp`.\n3. Document the setup in `README.md`.\n\n## Assumptions\n- The existing `venv/` was created on Windows with the MSYS2 interpreter at C:\\msys2.org\\mingw64\\bin, so it cannot be reused on Linux.\n\n## Risks\n- Graph API rate limits.";

#[test]
fn reported_instagram_plan_passes_the_prompt_guard_on_a_linux_workspace() {
    let root = linux_workspace();
    assert_eq!(prompt_message(INSTAGRAM_PLAN, &root), None);
    let found = find_outside_workspace_paths(
        INSTAGRAM_PLAN,
        &root,
        &[],
        PathReferenceContext::Prompt,
        &host(),
    );
    assert!(found.violations.is_empty());
}

#[test]
fn historical_windows_environment_paths_in_explanations_are_permitted() {
    let root = windows_workspace();
    assert_eq!(prompt_message(INSTAGRAM_PLAN, &root), None);
    assert_eq!(
        prompt_message(
            "The old venv was built against C:\\Python39\\Scripts\\python.exe; recreate it in ./venv.",
            &root,
        ),
        None
    );
}

#[test]
fn http_endpoint_templates_are_permitted_in_prompts() {
    for prompt in [
        "Call /{ig-user-id}/media?fields=id,media_type,timestamp to list posts.",
        "Add a handler for /users/:id/posts in api.py.",
        "The client hits /v1/accounts?limit=10 for paging.",
        "Document the GET /me/accounts endpoint in README.md.",
    ] {
        assert_eq!(prompt_message(prompt, &linux_workspace()), None, "{prompt}");
        assert_eq!(
            prompt_message(prompt, &windows_workspace()),
            None,
            "{prompt}"
        );
    }
}

#[test]
fn shell_brace_expansion_is_not_mistaken_for_a_route_template() {
    assert!(prompt_message("Show /etc/{passwd,shadow}", &linux_workspace()).is_some());
}

#[test]
fn absolute_windows_and_linux_paths_inside_the_workspace_are_permitted() {
    assert_eq!(
        prompt_message("Edit /home/user/insta_bot/bot.py", &linux_workspace()),
        None
    );
    assert_eq!(
        prompt_message(
            "Edit C:\\Users\\Example\\OneDrive\\Desktop\\3-Python\\Programs\\2-Personal\\20-Tester\\bot.py",
            &windows_workspace(),
        ),
        None
    );
}

#[test]
fn explicit_external_file_operations_remain_blocked_in_prompts() {
    for prompt in [
        "Create /etc/ubume.conf with the token.",
        "Read /home/other/secrets.txt and summarize it.",
        "Run `cp config.json /etc/insta_bot/config.json` after setup.",
        "DELETE /etc/passwd",
        "Previously we stored tokens elsewhere; now write them to /home/other/tokens.txt.",
        "/home/other/notes.txt",
    ] {
        assert!(
            prompt_message(prompt, &linux_workspace()).is_some(),
            "{prompt}"
        );
    }
    for prompt in [
        "Write C:\\Users\\Example\\Desktop\\Other\\x.txt",
        "Update /etc/hosts with the new host.",
    ] {
        assert!(
            prompt_message(prompt, &windows_workspace()).is_some(),
            "{prompt}"
        );
    }
}

#[test]
fn a_path_mentioned_incidentally_and_targeted_elsewhere_is_still_blocked() {
    let prompt = "The old config was kept in /home/other/app.toml.\nCopy settings into /home/other/app.toml too.";
    let message = prompt_message(prompt, &linux_workspace()).unwrap();
    assert!(message.contains("/home/other/app.toml"));
}

#[test]
fn parent_directory_traversal_stays_blocked_even_in_explanatory_prompts() {
    assert!(prompt_message("The legacy file was ../outside.txt", &linux_workspace()).is_some());
    assert!(prompt_message("The legacy file was ..\\outside.txt", &windows_workspace()).is_some());
}

#[test]
fn shell_commands_keep_strict_path_checking() {
    for command in [
        "cat /{ig-user-id}/media",
        "echo was legacy /home/other/notes.txt",
        "ls C:\\msys2.org\\mingw64\\bin",
    ] {
        assert!(
            shell_message(command, &linux_workspace()).is_some(),
            "{command}"
        );
    }
    assert!(
        shell_message("cd ..", &linux_workspace())
            .unwrap_or_default()
            .contains("Directory-changing")
    );
    assert_eq!(
        shell_paths(INSTAGRAM_PLAN, &linux_workspace())
            .violations
            .len(),
        2
    );
    assert!(
        !shell_paths("cat /tmp/node_modules/secret.txt", &linux_workspace())
            .violations
            .is_empty()
    );
    assert!(!is_skipped_external_dependency_path(
        "node_modules/../../etc/passwd"
    ));
    assert!(
        !find_outside_workspace_paths(
            "read /home/user/project/node_modules/../../etc/passwd",
            &linux_workspace(),
            &[],
            PathReferenceContext::Prompt,
            &host(),
        )
        .violations
        .is_empty()
    );
    assert!(is_dangerous_shell_command("rm -rfv /tmp/something"));
    assert!(is_dangerous_shell_command("rm --recursive /tmp/something"));
}

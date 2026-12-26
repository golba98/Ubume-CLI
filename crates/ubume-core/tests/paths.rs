//! Replays where the app keeps things against the reference (`parity/core/paths.ts`): the
//! settings, trust and configuration files, the app-data folders, and how a workspace root
//! is normalized and named, on macOS, Linux and under Windows path rules.

use std::collections::BTreeMap;

use serde::Deserialize;
use ubume_core::config::settings::{
    WorkspaceDisplayMode, format_terminal_title_path, format_workspace_branding_path,
    format_workspace_display_path, get_codex_config_file, get_codex_home,
    get_legacy_codexa_trust_store_file, get_legacy_settings_file, get_settings_file,
    get_ubume_trust_store_file,
};
use ubume_core::host::{Host, home_dir};
use ubume_core::workspace::app_data::{
    resolve_legacy_codexa_data_dir, resolve_legacy_conversation_dir, resolve_ubume_attachment_dir,
    resolve_ubume_chat_workspace_dir, resolve_ubume_conversation_dir, resolve_ubume_data_dir,
    resolve_ubume_debug_log_path, resolve_ubume_workspace_data_dir, workspace_storage_key,
};
use ubume_core::workspace::workspace_root::normalize_workspace_root;
use ubume_core::{Env, Platform};
use ubume_testkit::{Report, load_golden};

#[derive(Deserialize)]
struct Attachment {
    configured: String,
    dir: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Root {
    root: String,
    normalized: String,
    key: String,
    workspace_dir: String,
    workspace_dir_read_only: String,
    chat_dir: String,
    conversation_dir: String,
    legacy_conversation_dir: String,
    display: Vec<String>,
    title: Vec<String>,
    branding: String,
    attachments: Vec<Attachment>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Case {
    platform: String,
    env: BTreeMap<String, String>,
    cwd: String,
    home: String,
    codex_home: String,
    config_file: String,
    trust_file: String,
    legacy_trust_file: String,
    settings_file: String,
    legacy_settings_file: String,
    data_dir: String,
    legacy_data_dir: String,
    debug_log: String,
    roots: Vec<Root>,
}

#[derive(Deserialize)]
struct Kind {
    cases: Vec<Case>,
}

#[derive(Deserialize)]
struct Golden {
    posix: Kind,
    win32: Kind,
}

fn replay(name: &str, cases: &[Case]) {
    let mut report = Report::default();
    for (index, case) in cases.iter().enumerate() {
        let platform = match case.platform.as_str() {
            "darwin" => Platform::Darwin,
            "linux" => Platform::Linux,
            "win32" => Platform::Win32,
            other => panic!("unexpected platform {other}"),
        };
        let env = Env::from_pairs(platform, case.env.iter());
        let home = home_dir(&env);
        let host = Host::new(platform, env, &home, &case.cwd);
        let host = &host;
        let what = |field: &str| {
            format!(
                "{field} in case {index} ({}, {:?})",
                case.platform, case.env
            )
        };
        report.check(|| what("home"), home.clone(), case.home.clone());
        report.check(
            || what("Codex home"),
            get_codex_home(host),
            case.codex_home.clone(),
        );
        report.check(
            || what("config file"),
            get_codex_config_file(host),
            case.config_file.clone(),
        );
        report.check(
            || what("trust file"),
            get_ubume_trust_store_file(host),
            case.trust_file.clone(),
        );
        report.check(
            || what("legacy trust file"),
            get_legacy_codexa_trust_store_file(host),
            case.legacy_trust_file.clone(),
        );
        report.check(
            || what("settings file"),
            get_settings_file(host),
            case.settings_file.clone(),
        );
        report.check(
            || what("legacy settings file"),
            get_legacy_settings_file(host),
            case.legacy_settings_file.clone(),
        );
        report.check(
            || what("data folder"),
            resolve_ubume_data_dir(host),
            case.data_dir.clone(),
        );
        report.check(
            || what("legacy data folder"),
            resolve_legacy_codexa_data_dir(host),
            case.legacy_data_dir.clone(),
        );
        report.check(
            || what("debug log"),
            resolve_ubume_debug_log_path(host),
            case.debug_log.clone(),
        );
        for root in &case.roots {
            let text = root.root.as_str();
            let what = |field: &str| {
                format!(
                    "{field} of {text:?} in case {index} ({}, {:?})",
                    case.platform, case.env
                )
            };
            report.check(
                || what("normalized root"),
                normalize_workspace_root(text, host),
                root.normalized.clone(),
            );
            report.check(
                || what("storage key"),
                workspace_storage_key(text),
                root.key.clone(),
            );
            report.check(
                || what("workspace folder"),
                resolve_ubume_workspace_data_dir(host, text, false),
                root.workspace_dir.clone(),
            );
            report.check(
                || what("read-only workspace folder"),
                resolve_ubume_workspace_data_dir(host, text, true),
                root.workspace_dir_read_only.clone(),
            );
            report.check(
                || what("chat folder"),
                resolve_ubume_chat_workspace_dir(host, text),
                root.chat_dir.clone(),
            );
            report.check(
                || what("conversation folder"),
                resolve_ubume_conversation_dir(host, text),
                root.conversation_dir.clone(),
            );
            report.check(
                || what("legacy conversation folder"),
                resolve_legacy_conversation_dir(host, text),
                root.legacy_conversation_dir.clone(),
            );
            for (mode, (display, title)) in WorkspaceDisplayMode::ALL
                .iter()
                .zip(root.display.iter().zip(&root.title))
            {
                report.check(
                    || what(&format!("display path ({mode})")),
                    format_workspace_display_path(text, *mode, host),
                    display.clone(),
                );
                report.check(
                    || what(&format!("title path ({mode})")),
                    format_terminal_title_path(text, *mode, host),
                    title.clone(),
                );
            }
            report.check(
                || what("branding path"),
                format_workspace_branding_path(text, host),
                root.branding.clone(),
            );
            for attachment in &root.attachments {
                report.check(
                    || {
                        what(&format!(
                            "attachment folder for {:?}",
                            attachment.configured
                        ))
                    },
                    resolve_ubume_attachment_dir(host, text, &attachment.configured),
                    attachment.dir.clone(),
                );
            }
        }
    }
    assert!(cases.len() >= 200);
    report.finish(name);
}

#[test]
fn paths_on_macos_and_linux_match_the_reference() {
    let golden: Golden = load_golden("core", "paths.json");
    replay("core/paths posix", &golden.posix.cases);
}

#[test]
fn paths_under_windows_rules_match_the_reference() {
    let golden: Golden = load_golden("core", "paths.json");
    replay("core/paths win32", &golden.win32.cases);
}

/// A host whose current and previous data folders lie in `root`, and what lookups of `/work` in
/// each of them give.
fn host_with_data_folders(root: &std::path::Path) -> (Host, String, String) {
    let current = root.join("ubume").to_string_lossy().into_owned();
    let legacy = root.join("codexa").to_string_lossy().into_owned();
    let env = Env::from_pairs(
        Platform::Linux,
        [
            ("HOME", "/parity-home/user"),
            ("UBUME_DATA_DIR", current.as_str()),
            ("CODEXA_DATA_DIR", legacy.as_str()),
        ],
    );
    let host = Host::new(Platform::Linux, env, "/parity-home/user", "/work");
    let key = workspace_storage_key("/work");
    let in_current = host.join(&[&current, "workspaces", &key]);
    let in_legacy = host.join(&[&legacy, "workspaces", &key]);
    (host, in_current, in_legacy)
}

#[test]
fn a_read_only_lookup_falls_back_to_the_previous_data_folder() {
    let folder = tempfile::tempdir().unwrap();
    // The temporary folder of macOS is behind a link, which the import refuses.
    let root = folder.path().canonicalize().unwrap();
    let (host, in_current, in_legacy) = host_with_data_folders(&root);
    let read = || resolve_ubume_workspace_data_dir(&host, "/work", true);

    // Neither exists: the current folder is named.
    assert_eq!(read(), in_current);
    // Only the previous one exists: reading looks there and creates nothing.
    std::fs::create_dir(root.join("codexa")).unwrap();
    assert_eq!(read(), in_legacy);
    assert_eq!(
        resolve_legacy_conversation_dir(&host, "/work"),
        host.join(&[&in_legacy, "conversations"])
    );
    assert!(!root.join("ubume").exists());
    // A lookup for writing imports the previous folder, so reading looks in the current one next.
    assert_eq!(
        resolve_ubume_workspace_data_dir(&host, "/work", false),
        in_current
    );
    assert!(root.join("ubume").is_dir());
    assert_eq!(read(), in_current);
}

#[cfg(unix)]
#[test]
fn a_lookup_through_a_link_imports_nothing() {
    let folder = tempfile::tempdir().unwrap();
    let real = folder.path().canonicalize().unwrap().join("real");
    let root = real.with_file_name("link");
    std::fs::create_dir(&real).unwrap();
    std::os::unix::fs::symlink(&real, &root).unwrap();
    std::fs::create_dir(real.join("codexa")).unwrap();
    let (host, in_current, in_legacy) = host_with_data_folders(&root);
    let read = || resolve_ubume_workspace_data_dir(&host, "/work", true);

    assert_eq!(read(), in_legacy);
    assert_eq!(
        resolve_ubume_workspace_data_dir(&host, "/work", false),
        in_current
    );
    assert!(!real.join("ubume").exists());
    assert_eq!(read(), in_legacy);
    // Both exist: the current folder wins.
    std::fs::create_dir(real.join("ubume")).unwrap();
    assert_eq!(read(), in_current);
}

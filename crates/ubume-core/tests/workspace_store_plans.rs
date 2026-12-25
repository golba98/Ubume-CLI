//! Replays reviewed-plan storage as recorded from the reference
//! (`parity/core/workspace_store_plans.ts`): plan markdown as the review shows it, the plan
//! folder for each platform and set of variables, the name, bytes and mode of a saved plan,
//! and what reading a plan file gives.

#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;

use serde::Deserialize;
use serde_json::Value;
use ubume_core::workspace::plan_storage::{
    normalize_plan_review_markdown, read_plan, resolve_plan_dir, save_plan, save_plan_with,
};
use ubume_core::{Env, Host, ManualClock, Platform};
use ubume_testkit::{Report, load_golden};

#[derive(Deserialize)]
struct Golden {
    markdown: Vec<Markdown>,
    folders: Vec<Folder>,
    saves: Vec<Save>,
    failures: Vec<Failure>,
    reads: Vec<Read>,
}

#[derive(Deserialize)]
struct Markdown {
    text: String,
    root: Option<String>,
    out: String,
}

#[derive(Deserialize)]
struct Folder {
    platform: String,
    env: serde_json::Map<String, Value>,
    dir: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Save {
    time: String,
    workspace: String,
    content: String,
    dir: String,
    path: Option<String>,
    files: Vec<String>,
    mode: Option<u32>,
    dir_mode: Option<u32>,
    read_back: Option<String>,
}

#[derive(Deserialize)]
struct Failure {
    dir: String,
    path: Option<String>,
}

#[derive(Deserialize)]
struct Read {
    name: String,
    bytes: Value,
    text: Option<String>,
}

/// A host whose home and app folders are inside `base`, as `isolate()` sets them.
fn host(base: &str, platform: Platform) -> Host {
    let mut env = Env::new(platform);
    env.set("HOME", &format!("{base}/home"));
    env.set("USERPROFILE", &format!("{base}/home"));
    env.set("UBUME_DATA_DIR", &format!("{base}/data"));
    env.set("UBUME_PLAN_DIR", &format!("{base}/plans"));
    env.set("XDG_DATA_HOME", &format!("{base}/xdg"));
    Host::new(
        platform,
        env,
        &format!("{base}/home"),
        &format!("{base}/project"),
    )
}

fn millis(iso: &str) -> f64 {
    ubume_core::time::parse_iso(iso, ubume_core::time::Zone::UTC)
        .unwrap_or_else(|| panic!("{iso} is a time"))
}

#[test]
fn plan_storage_matches_the_reference() {
    let golden: Golden = load_golden("core", "workspace_store_plans.json");
    let mut report = Report::default();
    let root = tempfile::tempdir().unwrap();
    let base = fs::canonicalize(root.path())
        .unwrap()
        .to_string_lossy()
        .into_owned();
    // The random part of a plan's name is written as `<random>`.
    let random = regex::Regex::new(r"(-[0-9a-f]{8})-[0-9a-f]{8}\.md").unwrap();
    let mask = |text: &str| random.replace_all(text, "${1}-<random>.md").into_owned();
    let norm = |text: &str| mask(&text.replace(&base, "<base>"));
    let unnorm = |text: &str| text.replace("<base>", &base);

    for case in &golden.markdown {
        let root = match case.root.as_deref() {
            None | Some("<undefined>") => None,
            Some(root) => Some(root),
        };
        report.check(
            || format!("markdown {:?} in {:?}", case.text, case.root),
            normalize_plan_review_markdown(&case.text, root),
            case.out.clone(),
        );
    }

    for case in &golden.folders {
        let platform = match case.platform.as_str() {
            "darwin" => Platform::Darwin,
            _ => Platform::Linux,
        };
        let mut host = host(&base, platform);
        for name in [
            "UBUME_PLAN_DIR",
            "UBUME_DATA_DIR",
            "XDG_DATA_HOME",
            "CODEXA_PLAN_DIR",
        ] {
            match case.env.get(name).and_then(Value::as_str) {
                Some(value) => host.env.set(name, value),
                None => host.env.remove(name),
            }
        }
        report.check(
            || format!("plan folder on {} with {:?}", case.platform, case.env),
            norm(&resolve_plan_dir(&host)),
            case.dir.clone(),
        );
    }

    for case in &golden.saves {
        let mut host = host(&base, Platform::current());
        let dir = unnorm(&case.dir);
        host.env.set("UBUME_PLAN_DIR", &dir);
        let clock = ManualClock::new(millis(&case.time));
        let path = save_plan(&host, &clock, &case.content, &case.workspace);
        let what = || format!("plan saved at {} for {:?}", case.time, case.workspace);
        report.check(what, path.as_deref().map(norm), case.path.clone());
        let mut files: Vec<String> = fs::read_dir(&dir)
            .map(|entries| {
                entries
                    .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        files = files.iter().map(|file| mask(file)).collect();
        files.sort();
        report.check(|| format!("{} files", what()), files, case.files.clone());
        let mode = path
            .as_ref()
            .map(|path| fs::metadata(path).unwrap().permissions().mode() & 0o777);
        report.check(|| format!("{} mode", what()), mode, case.mode);
        let dir_mode = path
            .as_ref()
            .map(|_| fs::metadata(&dir).unwrap().permissions().mode() & 0o777);
        report.check(
            || format!("{} folder mode", what()),
            dir_mode,
            case.dir_mode,
        );
        let read_back = path.as_deref().and_then(read_plan);
        report.check(
            || format!("{} read back", what()),
            read_back,
            case.read_back.clone(),
        );
    }

    fs::write(format!("{base}/a-file"), "x").unwrap();
    for case in &golden.failures {
        let mut host = host(&base, Platform::current());
        host.env.set("UBUME_PLAN_DIR", &unnorm(&case.dir));
        let clock = ManualClock::new(0.0);
        report.check(
            || format!("plan saved in {:?}", case.dir),
            save_plan(&host, &clock, "content", "/workspace").map(|path| norm(&path)),
            case.path.clone(),
        );
    }

    fs::create_dir_all(format!("{base}/reads")).unwrap();
    for case in &golden.reads {
        let path = if case.name == "<nul in path>" {
            format!("{base}/x\0.md")
        } else {
            format!("{base}/reads/{}", case.name)
        };
        match &case.bytes {
            Value::Array(bytes) => {
                let bytes: Vec<u8> = bytes
                    .iter()
                    .map(|byte| byte.as_u64().unwrap() as u8)
                    .collect();
                fs::write(&path, bytes).unwrap();
            }
            Value::String(kind) if kind == "dir" => fs::create_dir_all(&path).unwrap(),
            _ => {}
        }
        report.check(
            || format!("reading {}", case.name),
            read_plan(&path),
            case.text.clone(),
        );
    }
    report.finish("workspace_store_plans");
}

// The reference's own tests of plan storage.

/// A host with none of the folder variables set, as the reference's tests leave it.
fn bare_host(platform: Platform, pairs: &[(&str, &str)]) -> Host {
    let mut env = Env::new(platform);
    env.set("HOME", "/home/test");
    for (name, value) in pairs {
        env.set(name, value);
    }
    Host::new(platform, env, "/home/test", "/work")
}

#[test]
fn the_plan_folder_variable_takes_priority() {
    let host = bare_host(Platform::Linux, &[("UBUME_PLAN_DIR", "/custom/plan/dir")]);
    assert_eq!(resolve_plan_dir(&host), "/custom/plan/dir");
}

#[test]
fn the_retired_plan_folder_variable_does_not_choose_where_plans_go() {
    let host = bare_host(
        Platform::Linux,
        &[("CODEXA_PLAN_DIR", "/custom/codexa/dir")],
    );
    assert_ne!(resolve_plan_dir(&host), "/custom/codexa/dir");
}

#[test]
fn windows_plans_go_under_local_app_data() {
    let host = bare_host(
        Platform::Win32,
        &[("LOCALAPPDATA", "C:\\Users\\test\\AppData\\Local")],
    );
    let dir = resolve_plan_dir(&host);
    assert_eq!(dir, "C:\\Users\\test\\AppData\\Local\\Ubume\\plans");
}

#[test]
fn windows_falls_back_to_roaming_app_data() {
    let host = bare_host(
        Platform::Win32,
        &[("APPDATA", "C:\\Users\\test\\AppData\\Roaming")],
    );
    let dir = resolve_plan_dir(&host);
    assert!(
        dir.contains("Ubume") && dir.contains("plans") && dir.contains("Roaming"),
        "{dir}"
    );
}

#[test]
fn the_data_folder_variable_moves_plans_on_every_platform() {
    for platform in [Platform::Win32, Platform::Darwin, Platform::Linux] {
        let host = bare_host(
            platform,
            &[
                ("UBUME_DATA_DIR", "/custom/data"),
                ("LOCALAPPDATA", "C:\\Users\\test\\AppData\\Local"),
            ],
        );
        assert_eq!(
            resolve_plan_dir(&host),
            host.join(&["/custom/data", "plans"]),
            "{platform:?}"
        );
    }
}

#[test]
fn macos_plans_go_under_application_support() {
    let host = bare_host(Platform::Darwin, &[]);
    assert_eq!(
        resolve_plan_dir(&host),
        "/home/test/Library/Application Support/Ubume/plans"
    );
}

#[test]
fn linux_plans_go_under_local_share() {
    let host = bare_host(Platform::Linux, &[]);
    assert_eq!(
        resolve_plan_dir(&host),
        "/home/test/.local/share/ubume/plans"
    );
}

#[test]
fn linux_follows_xdg_data_home() {
    let host = bare_host(Platform::Linux, &[("XDG_DATA_HOME", "/custom/xdg/data")]);
    assert_eq!(resolve_plan_dir(&host), "/custom/xdg/data/ubume/plans");
}

fn plan_host(dir: &str) -> Host {
    bare_host(Platform::current(), &[("UBUME_PLAN_DIR", dir)])
}

#[test]
fn saved_plans_are_named_by_time_and_workspace_hash() {
    let dir = tempfile::tempdir().unwrap();
    let host = plan_host(&dir.path().to_string_lossy());
    let clock = ManualClock::new(millis("2026-03-04T05:06:07.089Z"));
    let path = save_plan(&host, &clock, "# My Plan", "/some/workspace").unwrap();
    let name = path.rsplit('/').next().unwrap();
    let pattern = regex::Regex::new(
        r"^plan-\d{4}-\d{2}-\d{2}T\d{2}-\d{2}-\d{2}.*-[0-9a-f]{8}-[0-9a-f]{8}\.md$",
    )
    .unwrap();
    assert!(pattern.is_match(name), "{name}");
}

#[test]
fn a_taken_name_is_tried_again_with_a_new_suffix_up_to_five_times() {
    let dir = tempfile::tempdir().unwrap();
    let host = plan_host(&dir.path().to_string_lossy());
    let clock = ManualClock::new(millis("2026-03-04T05:06:07.089Z"));
    let taken = ["aaaaaaaa", "bbbbbbbb"];
    for suffix in taken {
        let path =
            save_plan_with(&host, &clock, "first", "/w", &mut || suffix.to_string()).unwrap();
        assert!(path.ends_with(&format!("-{suffix}.md")), "{path}");
    }
    let mut offered = vec!["aaaaaaaa", "bbbbbbbb", "cccccccc"].into_iter();
    let path = save_plan_with(&host, &clock, "second", "/w", &mut || {
        offered.next().unwrap().to_string()
    })
    .unwrap();
    assert!(path.ends_with("-cccccccc.md"), "{path}");
    assert_eq!(fs::read_to_string(&path).unwrap(), "second");
    // Earlier plans are never overwritten.
    let first = path.replace("cccccccc", "aaaaaaaa");
    assert_eq!(fs::read_to_string(first).unwrap(), "first");
    // Five names in a row taken: no plan.
    let mut tries = 0;
    let none = save_plan_with(&host, &clock, "third", "/w", &mut || {
        tries += 1;
        "aaaaaaaa".to_string()
    });
    assert_eq!(none, None);
    assert_eq!(tries, 5);
}

#[cfg(unix)]
#[test]
fn plans_and_their_folder_are_private_and_a_link_in_the_way_is_not_written_through() {
    let dir = tempfile::tempdir().unwrap();
    let plans = format!("{}/plans", dir.path().display());
    let host = plan_host(&plans);
    let clock = ManualClock::new(0.0);
    let path = save_plan_with(&host, &clock, "# Plan", "/w", &mut || {
        "01234567".to_string()
    })
    .unwrap();
    let mode = |path: &str| fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&plans), 0o700);
    assert_eq!(mode(&path), 0o600);
    // A dangling link at the chosen name is refused instead of followed.
    let victim = format!("{}/victim.md", dir.path().display());
    let linked = path.replace("01234567", "89abcdef");
    std::os::unix::fs::symlink(&victim, &linked).unwrap();
    let mut offered = vec!["89abcdef", "fedcba98"].into_iter();
    let again = save_plan_with(&host, &clock, "# Again", "/w", &mut || {
        offered.next().unwrap().to_string()
    })
    .unwrap();
    assert!(again.ends_with("-fedcba98.md"), "{again}");
    assert!(!std::path::Path::new(&victim).exists());
}

#[test]
fn a_saved_plan_reads_back() {
    let dir = tempfile::tempdir().unwrap();
    let host = plan_host(&dir.path().to_string_lossy());
    let content = "# Test Plan\n\n- Step 1\n- Step 2\n";
    let path = save_plan(&host, &ManualClock::new(0.0), content, "/workspace").unwrap();
    assert!(std::path::Path::new(&path).exists());
    assert_eq!(read_plan(&path).as_deref(), Some(content));
}

#[test]
fn a_failed_write_gives_no_path() {
    let host = plan_host("/nonexistent\0/bad/path");
    assert_eq!(
        save_plan(&host, &ManualClock::new(0.0), "content", "/workspace"),
        None
    );
}

#[test]
fn plans_are_not_written_into_the_workspace() {
    let plans = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let host = plan_host(&plans.path().to_string_lossy());
    let root = workspace.path().to_string_lossy().into_owned();
    save_plan(&host, &ManualClock::new(0.0), "# Plan", &root).unwrap();
    assert_eq!(fs::read_dir(workspace.path()).unwrap().count(), 0);
}

#[test]
fn reading_a_missing_plan_gives_nothing() {
    assert_eq!(read_plan("/nonexistent/file.md"), None);
}

#[test]
fn reading_a_plan_gives_its_text() {
    let file = tempfile::NamedTempFile::new().unwrap();
    fs::write(file.path(), "hello plan").unwrap();
    assert_eq!(
        read_plan(&file.path().to_string_lossy()).as_deref(),
        Some("hello plan")
    );
}

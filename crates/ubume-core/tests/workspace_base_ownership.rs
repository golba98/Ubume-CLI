//! Replays workspace leases against the reference (`parity/core/workspace_base_ownership.ts`):
//! the exact `owner.json` text, the lock's place in app data, how hand-written and hostile
//! `owner.json` files are read and reclaimed, busy messages, resource names and releasing.
//! Then the reference's own lease tests, with this process and short-lived children as owners.

use std::fs;
use std::path::Path;

use serde::Deserialize;
use serde_json::Value;
use ubume_core::workspace::ownership::{
    OwnershipError, OwnershipInfo, ProcessIdentity, acquire_ownership, acquire_ownership_as,
    hostname, inspect_ownership,
};
use ubume_core::{Env, Host, ManualClock, Platform};
use ubume_testkit::{Report, load_golden};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Write {
    host: String,
    token: String,
    now_ms: f64,
    text: String,
    locked_after_release: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Locks {
    data_dir: String,
    execution: String,
}

#[derive(Deserialize, Debug, PartialEq, Clone)]
#[serde(rename_all = "camelCase")]
struct Owner {
    pid: f64,
    host: String,
    token: String,
    created_at: String,
    start_time: Option<String>,
}

#[derive(Deserialize, Debug, PartialEq, Clone)]
#[serde(rename_all = "camelCase")]
struct Failure {
    message: String,
    exit_code: Option<i32>,
    owner: Option<Owner>,
}

#[derive(Deserialize)]
struct Inspected {
    locked: bool,
    owner: Option<Owner>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Read {
    content: Value,
    inspected: Inspected,
    acquired: Option<String>,
    locked_after_release: Option<bool>,
    error: Option<Failure>,
    locked_after_error: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Resource {
    resource: String,
    inspected: Option<bool>,
    inspect_error: Option<String>,
    acquired: Option<bool>,
    acquire_error: Option<Failure>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Golden {
    writes: Vec<Write>,
    locks: Locks,
    reads: Vec<Read>,
    file_lock: Failure,
    resources: Vec<Resource>,
    chat_busy: Failure,
    kept_for_newer_owner: bool,
}

const TOKEN: &str = "00000000-0000-4000-8000-000000000000";
const CREATED_AT: &str = "2026-02-25T06:13:20.123Z";

struct Fixture {
    _dir: tempfile::TempDir,
    base: String,
    host: Host,
    workspace: String,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let base = fs::canonicalize(dir.path())
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let env = Env::from_pairs(
        Platform::Linux,
        [
            ("UBUME_DATA_DIR", format!("{base}/data")),
            ("CODEXA_DATA_DIR", format!("{base}/legacy-data")),
        ],
    );
    let host = Host::new(Platform::Linux, env, &format!("{base}/home"), &base);
    let workspace = format!("{base}/project");
    Fixture {
        _dir: dir,
        base,
        host,
        workspace,
    }
}

fn identity(host: &str) -> ProcessIdentity {
    ProcessIdentity {
        pid: 4242,
        hostname: host.to_string(),
        start_time: None,
    }
}

fn owner_of(info: &OwnershipInfo) -> Owner {
    Owner {
        pid: info.pid,
        host: info.host.clone(),
        token: info.token.clone(),
        created_at: info.created_at.clone(),
        start_time: info.start_time.clone(),
    }
}

impl Fixture {
    fn hide(&self, text: &str) -> String {
        text.replace(&self.base, "<root>")
    }

    fn failure(&self, error: &OwnershipError) -> Failure {
        let (exit_code, owner) = match error {
            OwnershipError::Busy { owner, .. } => (Some(3), owner.as_deref().map(owner_of)),
            OwnershipError::Failed(_) => (None, None),
        };
        assert_eq!(error.exit_code(), exit_code.unwrap_or(1));
        Failure {
            message: self.hide(error.message()),
            exit_code,
            owner,
        }
    }
}

#[test]
fn leases_match_the_reference() {
    let golden: Golden = load_golden("core", "workspace_base_ownership.json");
    let fixture = fixture();
    let host = &fixture.host;
    let workspace = &fixture.workspace;
    let mut report = Report::default();
    // The lock sits in the workspace's data folder, named by a key of the workspace path, which
    // differs between the two runs.
    let data_dir =
        ubume_core::workspace::app_data::resolve_ubume_workspace_data_dir(host, workspace, true);
    let key = ubume_core::workspace::app_data::workspace_storage_key(workspace);
    let lock = format!("{data_dir}/locks/execution.lock");
    let hide_key = |path: &str| fixture.hide(path).replace(&key, "<key>");
    report.check(
        || "data folder".to_string(),
        hide_key(&data_dir),
        golden.locks.data_dir.clone(),
    );
    report.check(
        || "lock place".to_string(),
        hide_key(&lock),
        golden.locks.execution.clone(),
    );
    let owner_file = format!("{lock}/owner.json");

    // Locks the reference wrote read back as the owner it recorded.
    for write in &golden.writes {
        fs::create_dir_all(&lock).unwrap();
        fs::write(&owner_file, &write.text).unwrap();
        let inspected = inspect_ownership(host, workspace, "execution").unwrap();
        report.check(
            || format!("reading the reference's owner.json for {:?}", write.host),
            inspected.owner.as_ref().map(|owner| {
                (
                    owner.pid,
                    owner.host.clone(),
                    owner.token.clone(),
                    owner.created_at.clone(),
                    owner.to_json(),
                )
            }),
            Some((
                4242.0,
                write.host.clone(),
                write.token.clone(),
                ubume_core::time::to_iso_string(write.now_ms).unwrap(),
                write.text.clone(),
            )),
        );
        fs::remove_dir_all(&lock).unwrap();
    }

    for write in &golden.writes {
        let created_at = ubume_core::time::to_iso_string(write.now_ms).unwrap();
        let mut lease = acquire_ownership_as(
            host,
            workspace,
            "execution",
            &identity(&write.host),
            &write.token,
            &created_at,
        )
        .unwrap();
        report.check(
            || format!("owner.json for {:?}", write.host),
            fs::read_to_string(&owner_file).unwrap(),
            write.text.clone(),
        );
        lease.release().unwrap();
        report.check(
            || format!("lock after releasing {:?}", write.host),
            Path::new(&lock).exists(),
            write.locked_after_release,
        );
    }

    for (index, read) in golden.reads.iter().enumerate() {
        let what = |field: &str| format!("{field} of read {index}: {}", read.content);
        let _ = fs::remove_dir_all(&lock);
        fs::create_dir_all(&lock).unwrap();
        match &read.content {
            Value::String(text) => fs::write(&owner_file, text).unwrap(),
            Value::Object(kind) if kind.get("kind") == Some(&Value::from("dir")) => {
                fs::create_dir(&owner_file).unwrap();
            }
            _ => {}
        }
        let inspected = inspect_ownership(host, workspace, "execution").unwrap();
        report.check(|| what("locked"), inspected.locked, read.inspected.locked);
        report.check(
            || what("owner"),
            inspected.owner.as_ref().map(owner_of),
            read.inspected.owner.clone(),
        );
        match acquire_ownership_as(
            host,
            workspace,
            "execution",
            &identity("parity-host"),
            TOKEN,
            CREATED_AT,
        ) {
            Ok(mut lease) => {
                report.check(
                    || what("acquired"),
                    Some(fs::read_to_string(&owner_file).unwrap()),
                    read.acquired.clone(),
                );
                lease.release().unwrap();
                report.check(
                    || what("lock after release"),
                    Some(Path::new(&lock).exists()),
                    read.locked_after_release,
                );
            }
            Err(error) => {
                report.check(
                    || what("error"),
                    Some(fixture.failure(&error)),
                    read.error.clone(),
                );
                report.check(
                    || what("lock after error"),
                    Some(Path::new(&lock).exists()),
                    read.locked_after_error,
                );
            }
        }
    }
    let _ = fs::remove_dir_all(&lock);

    fs::write(&lock, "not a folder").unwrap();
    let error = acquire_ownership_as(
        host,
        workspace,
        "execution",
        &identity("parity-host"),
        TOKEN,
        CREATED_AT,
    )
    .unwrap_err();
    report.check(
        || "a file in the lock's place".to_string(),
        fixture.failure(&error),
        golden.file_lock.clone(),
    );
    fs::remove_file(&lock).unwrap();

    for resource in &golden.resources {
        let name = &resource.resource;
        let inspected = inspect_ownership(host, workspace, name);
        report.check(
            || format!("inspecting {name:?}"),
            (
                inspected.as_ref().ok().map(|state| state.locked),
                inspected.as_ref().err().cloned(),
            ),
            (resource.inspected, resource.inspect_error.clone()),
        );
        let acquired = acquire_ownership_as(
            host,
            workspace,
            name,
            &identity("parity-host"),
            TOKEN,
            CREATED_AT,
        );
        let got = match acquired {
            Ok(mut lease) => {
                lease.release().unwrap();
                (Some(true), None)
            }
            Err(error) => (None, Some(fixture.failure(&error))),
        };
        report.check(
            || format!("acquiring {name:?}"),
            got,
            (resource.acquired, resource.acquire_error.clone()),
        );
    }

    let chat_lock = lock.replace("execution.lock", "chat_busy.lock");
    fs::create_dir_all(&chat_lock).unwrap();
    fs::write(
        format!("{chat_lock}/owner.json"),
        r#"{"pid":1,"host":"parity-host","token":"old","createdAt":"2020-01-01T00:00:00.000Z"}"#,
    )
    .unwrap();
    let error = acquire_ownership_as(
        host,
        workspace,
        "chat_busy",
        &identity("parity-host"),
        TOKEN,
        CREATED_AT,
    )
    .unwrap_err();
    report.check(
        || "a busy conversation".to_string(),
        fixture.failure(&error),
        golden.chat_busy.clone(),
    );

    let mut replaced = acquire_ownership_as(
        host,
        workspace,
        "execution",
        &identity("parity-host"),
        TOKEN,
        CREATED_AT,
    )
    .unwrap();
    fs::write(
        &owner_file,
        r#"{"pid":1,"host":"parity-host","token":"newer","createdAt":"2020-01-01T00:00:00.000Z"}"#,
    )
    .unwrap();
    replaced.release().unwrap();
    report.check(
        || "a lock taken over by a newer owner".to_string(),
        Path::new(&lock).exists(),
        golden.kept_for_newer_owner,
    );
    report.finish("workspace leases");
}

// ─── The reference's lease tests ──────────────────────────────────────────────

fn clock() -> ManualClock {
    ManualClock::new(1_772_000_000_123.0)
}

#[test]
fn instances_in_different_workspaces_hold_execution_leases_at_the_same_time() {
    let fixture = fixture();
    let alpha = format!("{}/alpha", fixture.base);
    let beta = format!("{}/beta", fixture.base);
    let mut first = acquire_ownership(&fixture.host, &alpha, "execution", &clock()).unwrap();
    let mut second = acquire_ownership(&fixture.host, &beta, "execution", &clock()).unwrap();
    assert_eq!(first.owner.pid, f64::from(std::process::id()));
    assert_eq!(second.owner.host, hostname());
    assert_ne!(first.owner.token, second.owner.token);
    first.release().unwrap();
    second.release().unwrap();
}

#[test]
fn a_second_instance_in_the_same_workspace_is_refused_with_the_owner_and_workspace_named() {
    let fixture = fixture();
    let shared = format!("{}/shared project", fixture.base);
    let mut owner = acquire_ownership(&fixture.host, &shared, "execution", &clock()).unwrap();
    let error = acquire_ownership(&fixture.host, &shared, "execution", &clock()).unwrap_err();
    assert!(error.message().starts_with(&format!(
        "Another Ubume instance (process {} on {}) is running a task in {shared}.",
        std::process::id(),
        hostname()
    )));
    assert_eq!(error.exit_code(), 3);
    // The live owner keeps its lease.
    let inspected = inspect_ownership(&fixture.host, &shared, "execution").unwrap();
    assert_eq!(
        inspected.owner.map(|owner| owner.pid),
        Some(f64::from(std::process::id()))
    );
    owner.release().unwrap();
    // After a clean release the next instance gets it.
    acquire_ownership(&fixture.host, &shared, "execution", &clock())
        .unwrap()
        .release()
        .unwrap();
}

/// The id of a process that has already exited.
fn exited_pid() -> u32 {
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .arg("--list")
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let pid = child.id();
    child.wait().unwrap();
    pid
}

#[test]
fn a_crashed_owner_does_not_lock_the_workspace_forever() {
    let fixture = fixture();
    let target = format!("{}/crashed", fixture.base);
    let crashed = ProcessIdentity {
        pid: exited_pid(),
        ..ProcessIdentity::current()
    };
    // The child took the lease and exited without releasing it.
    acquire_ownership_as(
        &fixture.host,
        &target,
        "execution",
        &crashed,
        "crashed",
        CREATED_AT,
    )
    .unwrap();
    assert!(
        inspect_ownership(&fixture.host, &target, "execution")
            .unwrap()
            .locked
    );
    let mut lease = acquire_ownership(&fixture.host, &target, "execution", &clock()).unwrap();
    assert_eq!(lease.owner.pid, f64::from(std::process::id()));
    lease.release().unwrap();
    assert!(
        !inspect_ownership(&fixture.host, &target, "execution")
            .unwrap()
            .locked
    );
}

#[test]
#[cfg_attr(
    not(target_os = "linux"),
    ignore = "only Linux tells when a process started"
)]
fn a_live_pid_that_was_reused_by_another_process_is_reclaimed_the_recorded_owner_is_not() {
    let fixture = fixture();
    let target = format!("{}/reused", fixture.base);
    let this = ProcessIdentity::current();
    let record = |start_time: Option<&str>| {
        let lock = format!(
            "{}/data/workspaces/{}/locks/execution.lock",
            fixture.base,
            ubume_core::workspace::app_data::workspace_storage_key(&target)
        );
        fs::create_dir_all(&lock).unwrap();
        let owner = OwnershipInfo {
            pid: f64::from(this.pid),
            host: this.hostname.clone(),
            token: "stale".to_string(),
            created_at: "1970-01-01T00:00:00.000Z".to_string(),
            start_time: start_time.map(str::to_string),
        };
        fs::write(format!("{lock}/owner.json"), owner.to_json()).unwrap();
    };
    // This process is alive, but not the process that started at tick 1.
    record(Some("1"));
    let mut lease = acquire_ownership(&fixture.host, &target, "execution", &clock()).unwrap();
    assert!(lease.owner.start_time.is_some());
    lease.release().unwrap();

    record(this.start_time.as_deref());
    let error = acquire_ownership(&fixture.host, &target, "execution", &clock()).unwrap_err();
    assert!(error.message().contains("Another Ubume instance"));
    // Leases written before start times were recorded keep the id-only liveness check.
    record(None);
    let error = acquire_ownership(&fixture.host, &target, "execution", &clock()).unwrap_err();
    assert!(error.message().contains("Another Ubume instance"));
}

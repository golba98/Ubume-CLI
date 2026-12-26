//! Leases on a workspace's task execution and on single conversations, held as exclusive lock
//! folders in the workspace's app data. Each lease carries a random token, so releasing or
//! reclaiming a lock never removes a newer owner's lock, and a lock is reclaimed only when its
//! owner is provably dead: a process on this host that has exited, or whose process id now
//! belongs to another process.
//!
//! `owner.json` is written byte for byte as the TypeScript build of Ubume writes it, and the
//! liveness rules are the same, so the two builds can run side by side on the same data.

mod sys;

use std::fs;
use std::io;
use std::path::Path;
use std::sync::{LazyLock, OnceLock};

use regex::Regex;
use ubume_json::{Object, Value, json};

use crate::clock::Clock;
use crate::config::atomic_file::{create_private_dir_all, write_text_file_if_absent};
use crate::env::Platform;
use crate::host::Host;
use crate::workspace::app_data::resolve_ubume_workspace_data_dir;
use crate::workspace::workspace_files::node_fs_error;

/// The exit code of a process refused because another instance holds the lease.
pub const OWNERSHIP_BUSY_EXIT_CODE: i32 = 3;

/// Who holds a lease, as recorded in the lock's `owner.json`.
#[derive(Debug, Clone, PartialEq)]
pub struct OwnershipInfo {
    /// The owning process id: a positive integer, possibly beyond what a process id can be.
    pub pid: f64,
    /// The host the owner runs on.
    pub host: String,
    /// The lease's random token.
    pub token: String,
    /// When the lease was taken, as an ISO 8601 time.
    pub created_at: String,
    /// The owner's start time in clock ticks since boot (Linux only), so a reused process id is
    /// not taken for the owner.
    pub start_time: Option<String>,
}

impl OwnershipInfo {
    /// The text of `owner.json`: compact JSON keyed `pid`, `host`, `token`, `createdAt` and
    /// `startTime` in that order, with no `startTime` when there is none.
    pub fn to_json(&self) -> String {
        let mut value = json!({
            "pid": self.pid,
            "host": self.host,
            "token": self.token,
            "createdAt": self.created_at,
        });
        if let (Some(start_time), Value::Object(object)) = (&self.start_time, &mut value)
            && !start_time.is_empty()
        {
            object.insert("startTime".to_string(), json!(start_time));
        }
        ubume_json::stringify(&value)
    }

    /// Reads an owner from parsed `owner.json`; anything malformed is no owner.
    fn from_value(value: &Value) -> Option<OwnershipInfo> {
        let object = value.as_object()?;
        let pid = object.get("pid")?.as_f64()?;
        if !(pid.is_finite() && pid.fract() == 0.0 && pid > 0.0) {
            return None;
        }
        let text = |key: &str| object.get(key)?.as_str().map(str::to_string);
        let start_time = match object.get("startTime") {
            None => None,
            Some(Value::String(start_time)) => Some(start_time.clone()),
            Some(_) => return None,
        };
        Some(OwnershipInfo {
            pid,
            host: text("host")?,
            token: text("token")?,
            created_at: text("createdAt")?,
            start_time,
        })
    }
}

/// The process taking a lease: its id, host name and start time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessIdentity {
    /// The process id.
    pub pid: u32,
    /// The host name, as the operating system reports it.
    pub hostname: String,
    /// The process start time in clock ticks since boot, known on Linux only.
    pub start_time: Option<String>,
}

impl ProcessIdentity {
    /// This process.
    pub fn current() -> ProcessIdentity {
        let pid = std::process::id();
        ProcessIdentity {
            pid,
            hostname: hostname(),
            start_time: process_start_time(f64::from(pid)),
        }
    }
}

/// Why a lease could not be taken.
#[derive(Debug, Clone, PartialEq)]
pub enum OwnershipError {
    /// Another process holds the lease, or its owner cannot be shown to be dead.
    Busy {
        /// The holder, when its `owner.json` can be read.
        owner: Option<Box<OwnershipInfo>>,
        /// What to tell the user.
        message: String,
    },
    /// The resource name is invalid or the lock could not be read or written.
    Failed(String),
}

impl OwnershipError {
    fn busy(resource: &str, owner: Option<OwnershipInfo>, workspace: &str) -> OwnershipError {
        let holder = match &owner {
            Some(owner) => format!(
                "process {} on {}",
                ubume_text::js::number_to_string(owner.pid),
                owner.host
            ),
            None => "owner information unavailable".to_string(),
        };
        let message = if resource == "execution" {
            format!(
                "Another Ubume instance ({holder}) is running a task in {workspace}. Wait for \
                 it to finish or stop it there, then retry."
            )
        } else {
            format!("{resource} is busy ({holder}). Close the owning Ubume process and retry.")
        };
        OwnershipError::Busy {
            owner: owner.map(Box::new),
            message,
        }
    }

    /// The message to show.
    pub fn message(&self) -> &str {
        match self {
            OwnershipError::Busy { message, .. } | OwnershipError::Failed(message) => message,
        }
    }

    /// The process exit code this error calls for: 3 when busy, else 1.
    pub fn exit_code(&self) -> i32 {
        match self {
            OwnershipError::Busy { .. } => OWNERSHIP_BUSY_EXIT_CODE,
            OwnershipError::Failed(_) => 1,
        }
    }
}

impl std::fmt::Display for OwnershipError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.message())
    }
}

impl std::error::Error for OwnershipError {}

/// The state of a lock, read without taking or reclaiming it.
#[derive(Debug, Clone, PartialEq)]
pub struct OwnershipInspection {
    /// Whether the lock folder exists.
    pub locked: bool,
    /// Its owner, when `owner.json` can be read.
    pub owner: Option<OwnershipInfo>,
    /// That file as it was written, every key included, when the owner is known.
    pub owner_record: Option<Object>,
}

/// A held lease. Release it with [`OwnershipLease::release`]; a lease that is never released
/// stays until its process has exited, when the next owner reclaims it.
#[derive(Debug)]
pub struct OwnershipLease {
    /// The owner recorded for this lease.
    pub owner: OwnershipInfo,
    path: String,
    host: Host,
    released: bool,
}

impl OwnershipLease {
    /// Gives the lease up, unless the lock now belongs to another owner. Only the first call
    /// does anything.
    pub fn release(&mut self) -> Result<(), String> {
        if self.released {
            return Ok(());
        }
        self.released = true;
        if read_owner(&self.path, &self.host).map(|owner| owner.token)
            != Some(self.owner.token.clone())
        {
            return Ok(());
        }
        let retired = format!("{}.released-{}", self.path, self.owner.token);
        match fs::rename(&self.path, &retired) {
            Ok(()) => remove_tree(&retired),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(node_fs_error(&error, "rename", &self.path, Some(&retired))),
        }
    }
}

static RESOURCE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(?:execution|chat_[A-Za-z0-9-]+)$").expect("a valid pattern"));

/// The lock folder of `resource` in the workspace's app data.
fn lock_path(host: &Host, workspace: &str, resource: &str) -> Result<String, String> {
    if !RESOURCE.is_match(resource) {
        return Err("Invalid ownership resource.".to_string());
    }
    Ok(host.join(&[
        &resolve_ubume_workspace_data_dir(host, workspace, true),
        "locks",
        &format!("{resource}.lock"),
    ]))
}

fn read_owner(path: &str, host: &Host) -> Option<OwnershipInfo> {
    read_owner_record(path, host).map(|(owner, _)| owner)
}

/// The owner of the lock at `path` and its file as written.
fn read_owner_record(path: &str, host: &Host) -> Option<(OwnershipInfo, Object)> {
    let bytes = fs::read(host.join(&[path, "owner.json"])).ok()?;
    let value = ubume_json::parse_slice(&bytes).ok()?;
    let owner = OwnershipInfo::from_value(&value)?;
    match value {
        Value::Object(record) => Some((owner, record)),
        _ => None,
    }
}

/// Removes a folder and everything in it; a missing folder is fine.
fn remove_tree(path: &str) -> Result<(), String> {
    match fs::remove_dir_all(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => {
            Err(node_fs_error(&error, "rm", path, None))
        }
        _ => Ok(()),
    }
}

/// The host name, as the operating system reports it (`os.hostname()`). Read once.
pub fn hostname() -> String {
    static HOSTNAME: OnceLock<String> = OnceLock::new();
    HOSTNAME
        .get_or_init(|| sys::host_name().unwrap_or_default())
        .clone()
}

/// The start time of `pid` in clock ticks since boot (field 22 of `/proc/<pid>/stat`), known
/// on Linux only.
fn process_start_time(pid: f64) -> Option<String> {
    if Platform::current() != Platform::Linux {
        return None;
    }
    let stat = fs::read(format!(
        "/proc/{}/stat",
        ubume_text::js::number_to_string(pid)
    ))
    .ok()?;
    start_time_from_stat(&String::from_utf8_lossy(&stat))
}

/// Field 22 of a `/proc/<pid>/stat` line. The command name in field 2 is parenthesized and may
/// hold spaces and parentheses itself, so fields are counted from the last `)`.
fn start_time_from_stat(stat: &str) -> Option<String> {
    // Fields after the parenthesized command name start at field 3.
    let after = stat.rfind(')').map_or(1, |index| index + 2);
    let rest = stat.get(after..).unwrap_or_default();
    rest.split(' ').nth(19).map(str::to_string)
}

/// Whether a process with this id exists, as `process.kill(pid, 0)` tells: `Some(true)` when the
/// signal could be sent, `Some(false)` only when there is provably no such process, and `None`
/// for any other answer, such as a process of another user. Ids that are not positive 32-bit
/// signed integers, which `process.kill` refuses, are unknown.
pub(crate) fn process_exists(pid: f64) -> Option<bool> {
    if !(pid.fract() == 0.0 && (1.0..2_147_483_648.0).contains(&pid)) {
        return None;
    }
    let pid = u32::try_from(pid as i64).ok()?;
    match sys::probe_process(pid) {
        sys::Probe::Alive => Some(true),
        sys::Probe::Gone => Some(false),
        sys::Probe::Unknown => None,
    }
}

/// Whether the owner is provably dead: on this host, and either gone or replaced by another
/// process under the same id.
fn dead(owner: Option<&OwnershipInfo>, identity: &ProcessIdentity) -> bool {
    let Some(owner) = owner else {
        return false;
    };
    if owner.host != identity.hostname {
        return false;
    }
    match process_exists(owner.pid) {
        Some(false) => return true,
        None => return false,
        Some(true) => {}
    }
    // The id is alive; it is the owner only if it is the same process that took the lease.
    let Some(start_time) = owner.start_time.as_deref().filter(|time| !time.is_empty()) else {
        return false;
    };
    process_start_time(owner.pid).is_some_and(|current| current != start_time)
}

/// Reads a lock without taking or reclaiming it.
pub fn inspect_ownership(
    host: &Host,
    workspace: &str,
    resource: &str,
) -> Result<OwnershipInspection, String> {
    let path = lock_path(host, workspace, resource)?;
    let (owner, owner_record) = read_owner_record(&path, host).unzip();
    Ok(OwnershipInspection {
        locked: Path::new(&path).exists(),
        owner,
        owner_record,
    })
}

/// Takes the lease on `resource` (`execution`, or a `chat_…` conversation id) in `workspace`
/// for this process. A dead owner on this host is reclaimed; a live or unknown one makes it
/// [`OwnershipError::Busy`].
pub fn acquire_ownership(
    host: &Host,
    workspace: &str,
    resource: &str,
    clock: &dyn Clock,
) -> Result<OwnershipLease, OwnershipError> {
    let token = uuid::Uuid::new_v4().to_string();
    let created_at = crate::time::to_iso_string(clock.now_ms()).unwrap_or_default();
    acquire_ownership_as(
        host,
        workspace,
        resource,
        &ProcessIdentity::current(),
        &token,
        &created_at,
    )
}

/// [`acquire_ownership`] for a given process, token and creation time.
pub fn acquire_ownership_as(
    host: &Host,
    workspace: &str,
    resource: &str,
    identity: &ProcessIdentity,
    token: &str,
    created_at: &str,
) -> Result<OwnershipLease, OwnershipError> {
    let path = lock_path(host, workspace, resource).map_err(OwnershipError::Failed)?;
    let parent = host.join(&[&path, ".."]);
    create_private_dir_all(Path::new(&parent))
        .map_err(|error| OwnershipError::Failed(node_fs_error(&error, "mkdir", &parent, None)))?;
    let owner = OwnershipInfo {
        pid: f64::from(identity.pid),
        host: identity.hostname.clone(),
        token: token.to_string(),
        created_at: created_at.to_string(),
        start_time: identity.start_time.clone().filter(|time| !time.is_empty()),
    };
    for _ in 0..3 {
        match fs::create_dir(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                reclaim(host, &path, resource, workspace, identity, &owner.token)?;
                continue;
            }
            Err(error) => {
                return Err(OwnershipError::Failed(node_fs_error(
                    &error, "mkdir", &path, None,
                )));
            }
        }
        let owner_file = host.join(&[&path, "owner.json"]);
        let written = match write_text_file_if_absent(Path::new(&owner_file), &owner.to_json()) {
            Ok(true) => Ok(()),
            Ok(false) => Err(node_fs_error(
                &io::Error::from(io::ErrorKind::AlreadyExists),
                "open",
                &owner_file,
                None,
            )),
            Err(error) => Err(node_fs_error(&error, "open", &owner_file, None)),
        };
        if let Err(message) = written {
            let _ = fs::remove_dir_all(&path);
            return Err(OwnershipError::Failed(message));
        }
        return Ok(OwnershipLease {
            owner,
            path,
            host: host.clone(),
            released: false,
        });
    }
    Err(OwnershipError::busy(
        resource,
        read_owner(&path, host),
        workspace,
    ))
}

/// Removes the lock at `path` if its owner is dead, claiming the removal first so two
/// processes never both reclaim the same lock generation.
fn reclaim(
    host: &Host,
    path: &str,
    resource: &str,
    workspace: &str,
    identity: &ProcessIdentity,
    token: &str,
) -> Result<(), OwnershipError> {
    let previous = read_owner(path, host);
    if !dead(previous.as_ref(), identity) {
        return Err(OwnershipError::busy(resource, previous, workspace));
    }
    let guard = host.join(&[path, "reclaim"]);
    if fs::create_dir(&guard).is_err() {
        return Err(OwnershipError::busy(
            resource,
            read_owner(path, host),
            workspace,
        ));
    }
    let current = read_owner(path, host);
    let same_generation =
        current.as_ref().map(|owner| &owner.token) == previous.as_ref().map(|owner| &owner.token);
    if !same_generation || !dead(current.as_ref(), identity) {
        let _ = fs::remove_dir_all(&guard);
        return Err(OwnershipError::busy(resource, current, workspace));
    }
    let stale = format!("{path}.stale-{token}");
    if let Err(error) = fs::rename(path, &stale) {
        let _ = fs::remove_dir_all(&guard);
        return Err(OwnershipError::Failed(node_fs_error(
            &error,
            "rename",
            path,
            Some(&stale),
        )));
    }
    remove_tree(&stale).map_err(OwnershipError::Failed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owner_json_keeps_the_reference_key_order() {
        let owner = OwnershipInfo {
            pid: 42.0,
            host: "box".to_string(),
            token: "t".to_string(),
            created_at: "1970-01-01T00:00:00.000Z".to_string(),
            start_time: Some("7".to_string()),
        };
        assert_eq!(
            owner.to_json(),
            r#"{"pid":42,"host":"box","token":"t","createdAt":"1970-01-01T00:00:00.000Z","startTime":"7"}"#
        );
    }

    #[test]
    fn the_start_time_is_counted_from_the_last_parenthesis() {
        let fields: Vec<String> = (3..=30).map(|field| format!("f{field}")).collect();
        let tail = fields.join(" ");
        assert_eq!(
            start_time_from_stat(&format!("42 (a) b (c d)) {tail}")).as_deref(),
            Some("f22")
        );
        assert_eq!(
            start_time_from_stat(&format!("42 (bun) {tail}\n")).as_deref(),
            Some("f22")
        );
        // Without a parenthesis the line is read from its second character.
        assert_eq!(
            start_time_from_stat(&format!("x{tail}")).as_deref(),
            Some("f22")
        );
        assert_eq!(start_time_from_stat("42 (short) a b c"), None);
        assert_eq!(start_time_from_stat(")"), None);
        assert_eq!(start_time_from_stat(""), None);
    }

    #[test]
    fn process_ids_that_cannot_be_signalled_are_unknown() {
        assert_eq!(process_exists(2_147_483_648.0), None);
        assert_eq!(process_exists(0.0), None);
        assert_eq!(process_exists(1.5), None);
        assert_eq!(process_exists(f64::from(std::process::id())), Some(true));
    }
}

//! Confining a command on Windows. Reference: `dsh-sandbox-windows-acl`, whose arguments,
//! messages and exit code the runner keeps.
//!
//! The command runs with a token that may only write where one of a few identities may. Two of
//! those are made up here: one for the workspace and one for the session's own temporary
//! folder. The permission for the workspace stays on the folder, because putting it on every
//! file below takes long; the one for the temporary folder goes away with the folder.
//!
//! What the token cannot prevent, as in the reference: writing to what everyone may write to,
//! and through a hard link to a file elsewhere. Reading and the network are not restricted.

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::io::Write;
use std::path::Path;
use std::process::ExitCode;

use sha2::{Digest, Sha256};
use ubume_core::path::Flavor;
use ubume_text::js::is_whitespace;

use crate::fs::real_path;
use crate::sandbox::{SandboxMode, SandboxPolicy, sys};

/// The argument that makes this program run another one with a restricted token.
pub(super) const LAUNCH_ARGUMENT: &str = "--ubume-acl-run";

/// What every message of the runner starts with.
const NAME: &str = "windows-acl-run";

/// Exit code of every failure of the runner itself.
pub(super) const FAILURE_EXIT: u8 = 127;

/// Two numbers from the start of a digest, in the range an identity may use.
fn identity(digest: &[u8]) -> String {
    let number = |at: usize| {
        let bytes = [digest[at], digest[at + 1], digest[at + 2], digest[at + 3]];
        u32::from_le_bytes(bytes) % ((1 << 30) - 1) + 1
    };
    format!("S-1-4-{}-{}", number(0), number(4))
}

/// The identity that may write to the workspace `root`. It is the same every time, so the
/// permission is put on the folder only once.
fn workspace_sid(root: &str) -> String {
    identity(&Sha256::digest(root.as_bytes()))
}

/// The identity that may write to the temporary folder `folder`.
fn temp_sid(folder: &str) -> String {
    let digest = Sha256::new()
        .chain_update(b"temp\0")
        .chain_update(folder.as_bytes())
        .finalize();
    format!("{}-1", identity(&digest))
}

/// Whether `folder` is `root` or lies in it, with every link resolved.
fn contains(root: &str, folder: &str) -> Result<bool, String> {
    let real = |path: &str| real_path(path).map_err(|error| format!("{path}: {error}"));
    Ok(is_within(&real(root)?, &real(folder)?))
}

/// The same for two resolved Windows paths.
fn is_within(root: &str, folder: &str) -> bool {
    let flavor = Flavor::Win32;
    let way = flavor.relative("C:\\", root, folder);
    way.is_empty() || !(flavor.is_absolute(&way) || way == ".." || way.starts_with("..\\"))
}

/// Refuses a folder for temporary files inside the workspace: what may write to one could write
/// to the other.
fn check_temp_root(workspace: &str, temp: &str) -> Result<(), String> {
    if contains(workspace, temp)? {
        return Err(format!(
            "Windows ACL temp root must be outside the workspace: workspace={workspace}; \
             temp={temp}"
        ));
    }
    Ok(())
}

/// The permissions given to commands while the runtime runs.
#[derive(Default)]
pub(super) struct Grants {
    workspaces: HashSet<String>,
    /// The temporary folder of each session in each workspace.
    temps: HashMap<(String, String), String>,
}

impl Grants {
    /// Lets commands write to the workspace, and returns the session's own temporary folder,
    /// made in `temp_root` the first time.
    fn prepare(
        &mut self,
        session_id: &str,
        workspace: &str,
        temp_root: &str,
    ) -> Result<String, String> {
        check_temp_root(workspace, temp_root)?;
        if !self.workspaces.contains(workspace) {
            sys::allow_writes(workspace, &workspace_sid(workspace))?;
            self.workspaces.insert(workspace.to_string());
        }
        let key = (session_id.to_string(), workspace.to_string());
        if let Some(folder) = self.temps.get(&key) {
            return Ok(folder.clone());
        }
        let name = format!("dsh-{}", uuid::Uuid::new_v4().simple());
        let folder = Flavor::Win32.join(&[temp_root, &name]);
        std::fs::create_dir(&folder).map_err(|error| format!("{folder}: {error}"))?;
        if let Err(problem) = sys::allow_writes(&folder, &temp_sid(&folder)) {
            let _ = remove_temp(&folder);
            return Err(problem);
        }
        self.temps.insert(key, folder.clone());
        Ok(folder)
    }

    /// Takes the permissions for the temporary folders back and removes them. Returns what
    /// went wrong; everything is tried.
    pub(super) fn close(&mut self) -> Vec<String> {
        self.workspaces.clear();
        self.temps
            .drain()
            .filter_map(|(_, folder)| remove_temp(&folder).err())
            .collect()
    }

    /// The arguments of the runner for `policy`, up to the `--` before the command.
    pub(super) fn arguments(
        &mut self,
        policy: &SandboxPolicy,
        session_id: &str,
        temp_root: &str,
    ) -> Result<Vec<String>, String> {
        let workspace = &policy.workspace_root;
        let mode = policy.mode.id();
        let mut arguments = vec!["--workspace", workspace, "--mode", mode]
            .into_iter()
            .map(str::to_string)
            .collect::<Vec<_>>();
        if policy.mode == SandboxMode::WorkspaceWrite {
            let temp = self.prepare(session_id, workspace, temp_root)?;
            let sids = (workspace_sid(workspace), temp_sid(&temp));
            for (name, value) in [
                ("--temp", temp),
                ("--write-sid", sids.0),
                ("--temp-write-sid", sids.1),
            ] {
                arguments.extend([name.to_string(), value]);
            }
        }
        Ok(arguments)
    }
}

/// Takes the permission for a temporary folder back and removes it.
fn remove_temp(folder: &str) -> Result<(), String> {
    let revoked = sys::revoke_writes(folder, &temp_sid(folder));
    let removed = match std::fs::remove_dir_all(folder) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            Err(format!("{folder}: {error}"))
        }
        _ => Ok(()),
    };
    revoked.and(removed)
}

/// What the runner was asked to do.
#[derive(Debug, PartialEq, Eq)]
struct Request {
    workspace: String,
    /// The session's temporary folder, under `workspace-write` only.
    temp: Option<String>,
    command: Vec<String>,
}

/// Reads the arguments after [`LAUNCH_ARGUMENT`]. The identities must belong to the folders:
/// a runner that restricts less than it was told to must not start.
fn parse(arguments: &[String]) -> Result<Request, String> {
    let mut given: HashMap<&str, &String> = HashMap::new();
    let mut rest = arguments.iter();
    while let Some(name) = rest.next() {
        if name == "--" {
            break;
        }
        let value = rest
            .next()
            .ok_or_else(|| format!("missing value after {name}"))?;
        match name.as_str() {
            "--workspace" | "--temp" | "--mode" | "--write-sid" | "--temp-write-sid" => {
                given.insert(name, value);
            }
            _ => return Err(format!("unknown argument: {name}")),
        }
    }
    let command: Vec<String> = rest.cloned().collect();
    let workspace = given.get("--workspace").ok_or("missing --workspace")?;
    let mode = given
        .get("--mode")
        .map_or("undefined", |mode| mode.as_str());
    let sids = (given.get("--write-sid"), given.get("--temp-write-sid"));
    let temp = match (SandboxMode::from_id(mode), given.get("--temp"), sids) {
        (Some(SandboxMode::ReadOnly), None, (None, None)) => None,
        (Some(SandboxMode::ReadOnly), ..) => {
            return Err("read-only does not accept --temp, --write-sid or --temp-write-sid".into());
        }
        (Some(SandboxMode::WorkspaceWrite), Some(temp), (Some(write), Some(temp_write))) => {
            if **write != workspace_sid(workspace) {
                return Err("--write-sid does not match --workspace".into());
            }
            if **temp_write != temp_sid(temp) {
                return Err("--temp-write-sid does not match --temp".into());
            }
            Some((*temp).clone())
        }
        (Some(SandboxMode::WorkspaceWrite), ..) => {
            return Err(
                "workspace-write requires --temp, --write-sid and --temp-write-sid together".into(),
            );
        }
        (Some(SandboxMode::DangerFullAccess) | None, ..) => {
            return Err(format!("unknown mode: {mode}"));
        }
    };
    if command.is_empty() {
        return Err("missing command after --".into());
    }
    Ok(Request {
        workspace: (*workspace).clone(),
        temp,
        command,
    })
}

/// One argument as programs on Windows read it back.
fn quoted(argument: &str) -> String {
    if argument.is_empty() {
        return "\"\"".to_string();
    }
    if !argument.chars().any(|c| c == '"' || is_whitespace(c)) {
        return argument.to_string();
    }
    let mut quoted = String::from("\"");
    let mut backslashes = 0;
    for character in argument.chars() {
        match character {
            '\\' => backslashes += 1,
            // Backslashes count only before a quote, where each has to be doubled.
            '"' => {
                quoted.push_str(&"\\".repeat(backslashes * 2 + 1));
                quoted.push('"');
                backslashes = 0;
            }
            other => {
                quoted.push_str(&"\\".repeat(backslashes));
                quoted.push(other);
                backslashes = 0;
            }
        }
    }
    quoted.push_str(&"\\".repeat(backslashes * 2));
    quoted.push('"');
    quoted
}

/// `command` as one command line.
fn command_line(command: &[String]) -> String {
    let parts: Vec<String> = command.iter().map(|part| quoted(part)).collect();
    parts.join(" ")
}

/// Checks the folders and runs the command. Returns its exit code.
fn run(request: &Request) -> Result<i32, String> {
    let folders = [
        ("--workspace", Some(&request.workspace)),
        ("--temp", request.temp.as_ref()),
    ];
    for (name, folder) in folders {
        if let Some(folder) = folder.filter(|folder| !Path::new(folder).is_dir()) {
            return Err(format!("{name} is not an existing directory: {folder}"));
        }
    }
    let mut sids = Vec::new();
    if let Some(temp) = &request.temp {
        check_temp_root(&request.workspace, temp)?;
        if contains(temp, &request.workspace)? {
            return Err(format!(
                "AclSandbox private temp directory must be disjoint from writable directories: \
                 writable={}; temp={temp}",
                request.workspace
            ));
        }
        sids.extend([workspace_sid(&request.workspace), temp_sid(temp)]);
    }
    sys::run_restricted(
        &request.command[0],
        &command_line(&request.command),
        &sids,
        request.temp.as_deref(),
    )
}

/// Runs the command `arguments` name with a restricted token, and ends with its exit code. A
/// failure of the runner itself is reported and the command does not run.
pub(super) fn launch(arguments: &[OsString]) -> ExitCode {
    let arguments: Option<Vec<String>> = arguments
        .iter()
        .map(|argument| argument.to_str().map(str::to_string))
        .collect();
    let ending = arguments
        .ok_or_else(|| "an argument is not valid Unicode".to_string())
        .and_then(|arguments| parse(&arguments))
        .and_then(|request| run(&request));
    match ending {
        // An exit code on Windows has 32 bits, and `ExitCode` only holds 8.
        Ok(code) => std::process::exit(code),
        Err(problem) => {
            let _ = writeln!(std::io::stderr(), "{NAME}: {problem}");
            ExitCode::from(FAILURE_EXIT)
        }
    }
}

#[cfg(test)]
mod tests {
    use ubume_json::Value;

    use super::*;

    fn text(value: &Value) -> String {
        value.as_str().unwrap().to_string()
    }

    #[test]
    fn identities_and_command_lines_match_the_reference() {
        let file = ubume_testkit::golden_dir("agent").join("sandbox.json");
        let golden = ubume_json::parse(&std::fs::read_to_string(file).unwrap()).unwrap();
        let mut report = ubume_testkit::Report::default();
        for case in golden["identities"].as_array().unwrap() {
            let folder = text(&case["folder"]);
            report.check(
                || format!("identities of {folder:?}"),
                (workspace_sid(&folder), temp_sid(&folder)),
                (text(&case["workspace"]), text(&case["temp"])),
            );
        }
        for case in golden["commandLines"].as_array().unwrap() {
            let command: Vec<String> = case["command"]
                .as_array()
                .unwrap()
                .iter()
                .map(text)
                .collect();
            report.check(
                || format!("command line of {command:?}"),
                command_line(&command),
                text(&case["line"]),
            );
        }
        report.finish("Windows sandbox");
    }

    #[test]
    fn a_folder_is_within_itself_and_what_holds_it() {
        for (root, folder, within) in [
            ("C:\\work", "C:\\work", true),
            ("C:\\work", "c:\\WORK\\temp", true),
            ("C:\\work", "C:\\work..\\temp", false),
            ("C:\\work", "C:\\work\\..temp", true),
            ("C:\\work", "C:\\workshop", false),
            ("C:\\work\\temp", "C:\\work", false),
            ("C:\\work", "D:\\work", false),
            ("C:\\", "C:\\Temp", true),
        ] {
            assert_eq!(is_within(root, folder), within, "{folder} in {root}");
        }
    }

    fn parsed(arguments: &[&str]) -> Result<Request, String> {
        let arguments: Vec<String> = arguments.iter().map(ToString::to_string).collect();
        parse(&arguments)
    }

    #[test]
    fn the_runner_accepts_only_what_fits_together() {
        let (workspace, temp) = ("C:\\work", "C:\\Temp\\dsh-1");
        let (write, temp_write) = (workspace_sid(workspace), temp_sid(temp));
        let read_only = ["--workspace", workspace, "--mode", "read-only"];
        let with = |more: &[&str]| parsed(&[&read_only, more].concat());
        assert_eq!(
            with(&["--", "cmd", "--mode", "x"]),
            Ok(Request {
                workspace: workspace.to_string(),
                temp: None,
                command: ["cmd", "--mode", "x"].map(String::from).to_vec(),
            })
        );
        assert!(with(&["--temp", temp, "--", "cmd"]).is_err());
        assert!(with(&["--write-sid", &write, "--", "cmd"]).is_err());
        assert!(with(&["--"]).is_err());
        assert!(with(&["--mode"]).is_err());
        assert!(with(&["--other", "x", "--", "cmd"]).is_err());
        let full = [
            "--workspace",
            workspace,
            "--mode",
            "workspace-write",
            "--temp",
            temp,
            "--write-sid",
            &write,
            "--temp-write-sid",
            &temp_write,
            "--",
            "cmd",
        ];
        assert_eq!(parsed(&full).unwrap().temp.as_deref(), Some(temp));
        // Each of the three belongs to the others, and none may be left out or replaced.
        for name in [4, 6, 8] {
            let mut left_out = full.to_vec();
            left_out.drain(name..name + 2);
            assert!(parsed(&left_out).is_err(), "without {}", full[name]);
            let mut replaced = full;
            replaced[name + 1] = "S-1-1-0";
            assert!(parsed(&replaced).is_err(), "another {}", full[name]);
        }
        let mut open = full;
        open[3] = "danger-full-access";
        assert_eq!(
            parsed(&open),
            Err("unknown mode: danger-full-access".into())
        );
        assert_eq!(parsed(&["--", "cmd"]), Err("missing --workspace".into()));
    }

    #[test]
    fn temporary_files_never_go_inside_the_workspace() {
        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path().to_string_lossy().into_owned();
        let inside = workspace.path().join("temp");
        std::fs::create_dir(&inside).unwrap();
        let policy = SandboxPolicy {
            mode: SandboxMode::WorkspaceWrite,
            workspace_root: root,
        };
        let mut grants = Grants::default();
        let refused = grants.arguments(&policy, "s", &inside.to_string_lossy());
        // Only Windows has the paths this compares.
        if ubume_core::Platform::current().is_windows() {
            assert!(
                refused
                    .unwrap_err()
                    .contains("must be outside the workspace")
            );
        } else {
            assert!(refused.is_err());
        }
        assert!(grants.close().is_empty());
        assert!(std::fs::read_dir(&inside).unwrap().next().is_none());
    }
}

//! Checks whether this repository can publish to GitHub: the GitHub CLI and its login, the
//! origin remote, and whether the Git folder is writable; then picks a publishing flow from
//! what was found. Nothing here pushes, creates or changes anything.

use std::io::Read;
use std::process::{Child, Stdio};
use std::sync::LazyLock;
use std::thread;
use std::time::{Duration, Instant};

use regex::Regex;
use serde::Serialize;
use ubume_text::js;
use ubume_text::sanitize::sanitize_terminal_output;

use crate::headless::redact::JS_SPACE;
use crate::host::Host;
use crate::process::command_runner::{
    check_write_access, child_environment, spawn_child, terminate_process,
};

/// Leads every Git call, so that a repository's own configuration cannot make Git run a
/// program (a file system monitor, an `ssh` command, an `ext::` transport or a credential
/// helper).
pub const SAFE_GIT_FLAGS: [&str; 8] = [
    "-c",
    "core.fsmonitor=false",
    "-c",
    "core.sshCommand=false",
    "-c",
    "protocol.ext.allow=never",
    "-c",
    "credential.helper=",
];

crate::string_enum! {
    /// Where a repository's origin is hosted.
    pub enum RepoProvider {
        Github = "github",
        Other = "other",
    }
}

/// Who owns the origin repository and where it is hosted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RepoIdentity {
    /// Empty for a non-GitHub remote.
    pub owner: String,
    /// Empty for a non-GitHub remote.
    pub repo: String,
    pub provider: RepoProvider,
    /// The remote URL, trimmed.
    pub remote_url: String,
}

crate::string_enum! {
    /// The verdict of one check.
    pub enum DiagnosticStatus {
        Pass = "PASS",
        Fail = "FAIL",
        Partial = "PARTIAL",
    }
}

/// The result of one publishing check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagnosticResult {
    /// What was checked, such as `GH CLI`.
    pub path: String,
    pub status: DiagnosticStatus,
    /// What the check saw.
    pub evidence: String,
    /// What stands in the way, if anything.
    pub blocker: Option<String>,
    pub recommended_use: bool,
}

impl DiagnosticResult {
    fn failing(path: &str) -> DiagnosticResult {
        DiagnosticResult {
            path: path.to_string(),
            status: DiagnosticStatus::Fail,
            evidence: String::new(),
            blocker: None,
            recommended_use: false,
        }
    }
}

crate::string_enum! {
    /// The publishing flow the checks allow.
    pub enum RecommendedFlow {
        LocalGitAndGhCli = "Local Git + GH CLI",
        LocalGitAndConnector = "Local Git + connector PR creation",
        ConnectorOnly = "Connector-only",
        CannotPublish = "Cannot publish yet",
    }
}

fn pattern(source: &str) -> Regex {
    Regex::new(source).unwrap_or_else(|error| panic!("invalid pattern {source}: {error}"))
}

static HTTPS_REMOTE: LazyLock<Regex> = LazyLock::new(|| {
    pattern(
        r"^(?i-u:https?://)(?:[^/@]+@)?(?i-u:(?:www\.)?github\.com/)([^/]+)/([^/.]+?)(?i-u:\.git)?/?$",
    )
});
/// `userinfo@` after the scheme of a URL; the pattern cannot say "unless it is `git@`", so
/// that is checked on each match.
static URL_USERINFO: LazyLock<Regex> = LazyLock::new(|| {
    pattern(&format!(
        r"((?i-u:[a-z][a-z0-9+.-]*)://)([^/@{JS_SPACE}]+)@"
    ))
});
static SSH_REMOTE: LazyLock<Regex> = LazyLock::new(|| {
    pattern(r"^(?i-u:(?:ssh://)?git@github\.com)[:/]([^/]+)/([^/.]+?)(?i-u:\.git)?/?$")
});
static TOKEN_SCOPES: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"Token scopes: ([^\n\r\x{2028}\x{2029}]*)"));

/// `text` with the credentials of every URL in it replaced by `***`; `git@` is kept, as that
/// is the user of SSH remotes and no secret.
fn redact_url_credentials(text: &str) -> String {
    URL_USERINFO
        .replace_all(text, |captures: &regex::Captures<'_>| {
            if captures[2].eq_ignore_ascii_case("git") {
                captures[0].to_string()
            } else {
                format!("{}***@", &captures[1])
            }
        })
        .into_owned()
}

/// Recognizes GitHub HTTPS and SSH remotes. Any other URL is an identity with the `other`
/// provider; an absent or empty URL is none.
pub fn parse_repo_identity(remote_url: Option<&str>) -> Option<RepoIdentity> {
    let url = redact_url_credentials(js::trim(remote_url.filter(|url| !url.is_empty())?));
    let url = url.as_str();
    for remote in [&*HTTPS_REMOTE, &*SSH_REMOTE] {
        if let Some(captures) = remote.captures(url) {
            return Some(RepoIdentity {
                owner: captures[1].to_string(),
                repo: captures[2].to_string(),
                provider: RepoProvider::Github,
                remote_url: url.to_string(),
            });
        }
    }
    Some(RepoIdentity {
        owner: String::new(),
        repo: String::new(),
        provider: RepoProvider::Other,
        remote_url: url.to_string(),
    })
}

/// How long each Git or GitHub CLI command may run.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(8);

fn read_all(pipe: Option<impl Read + Send + 'static>) -> thread::JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(mut pipe) = pipe {
            let _ = pipe.read_to_end(&mut bytes);
        }
        bytes
    })
}

fn wait_with_timeout(child: &mut Child) -> Option<std::process::ExitStatus> {
    let deadline = Instant::now() + COMMAND_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Some(status),
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(5)),
            Ok(None) => {
                terminate_process(child.id());
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            Err(_) => return None,
        }
    }
}

/// Runs `executable` with `args` in the host's folder and returns its standard output; a
/// launch failure, a non-zero exit or the time limit is an error.
fn exec_sync(
    executable: &str,
    args: &[String],
    display: &str,
    host: &Host,
    env: &crate::env::Env,
) -> Result<(String, String), String> {
    let mut child = spawn_child(
        executable,
        args,
        &host.cwd,
        env,
        &host.env,
        Stdio::null(),
        false,
    )
    .map_err(|failure| failure.message)?;
    let stdout = read_all(child.stdout.take());
    let stderr = read_all(child.stderr.take());
    let status = wait_with_timeout(&mut child);
    let stdout = stdout.join().unwrap_or_default();
    let stderr = stderr.join().unwrap_or_default();
    match status {
        Some(status) if status.success() => Ok((
            String::from_utf8_lossy(&stdout).into_owned(),
            String::from_utf8_lossy(&stderr).into_owned(),
        )),
        Some(_) => Err(format!("Command failed: {display}")),
        None => Err(format!("spawnSync {executable} ETIMEDOUT")),
    }
}

/// Runs `executable` with `args` and no shell, with the Windows rule that the current folder
/// is never searched for programs.
fn exec_file(executable: &str, args: &[&str], host: &Host) -> Result<(String, String), String> {
    let args: Vec<String> = args.iter().map(|arg| (*arg).to_string()).collect();
    let display = format!("{executable} {}", args.join(" "));
    let env = child_environment(None, host);
    exec_sync(executable, &args, &display, host, &env)
}

/// `git` with the fixed safe flags first.
fn exec_git(args: &[&str], host: &Host) -> Result<(String, String), String> {
    let all: Vec<&str> = SAFE_GIT_FLAGS.iter().chain(args).copied().collect();
    exec_file("git", &all, host)
}

/// The origin URL of the repository in the host's folder, shown without credentials; `None`
/// when Git or the remote is unavailable.
pub fn get_local_git_remote_url(host: &Host) -> Option<String> {
    exec_git(&["remote", "get-url", "origin"], host)
        .ok()
        .map(|(stdout, _)| redact_url_credentials(js::trim(&stdout)))
}

/// Checks that the GitHub CLI is installed and logged in (with the `repo` scope when it
/// lists scopes), without creating anything.
pub fn check_gh_cli(host: &Host) -> DiagnosticResult {
    let mut result = DiagnosticResult::failing("GH CLI");
    match exec_file("gh", &["--version"], host) {
        Ok((stdout, _)) => {
            result.evidence = sanitize_terminal_output(stdout.split('\n').next().unwrap_or(""));
        }
        Err(_) => {
            result.blocker = Some("gh CLI not installed or not in PATH".to_string());
            return result;
        }
    }
    // The login report is not structured; known strings are matched.
    match exec_file("gh", &["auth", "status"], host) {
        Ok((auth_status, _)) => {
            result.evidence.push_str(" | Authenticated");
            let scopes = auth_status
                .contains("Token scopes")
                .then(|| TOKEN_SCOPES.captures(&auth_status))
                .flatten()
                .map(|captures| captures[1].to_string());
            match scopes {
                Some(scopes) if !scopes.is_empty() && !scopes.contains("repo") => {
                    result.status = DiagnosticStatus::Partial;
                    result.blocker = Some("Token missing 'repo' scope".to_string());
                }
                _ => result.status = DiagnosticStatus::Pass,
            }
        }
        Err(_) => result.blocker = Some("Not logged in to GitHub CLI".to_string()),
    }
    result
}

/// Checks that the origin remote answers `git ls-remote`, without pushing or changing refs.
pub fn check_local_git_remote(host: &Host) -> DiagnosticResult {
    let mut result = DiagnosticResult::failing("Local git remote");
    let outcome = exec_git(&["remote", "-v"], host).and_then(|(stdout, _)| {
        result.evidence = sanitize_terminal_output(&redact_url_credentials(
            stdout.split('\n').next().unwrap_or(""),
        ));
        exec_git(&["ls-remote", "origin", "HEAD"], host)
    });
    match outcome {
        Ok(_) => result.status = DiagnosticStatus::Pass,
        Err(_) => {
            result.blocker =
                Some("Cannot reach origin remote (check connectivity or remote URL)".to_string());
        }
    }
    result
}

/// Whether the current user may write `path`: Node's `accessSync(path, W_OK)`, with its
/// error message.
fn check_writable(path: &str) -> Result<(), String> {
    check_write_access(std::path::Path::new(path)).map_err(|error| {
        let (code, description) = match (error.raw_os_error(), error.kind()) {
            (_, std::io::ErrorKind::NotFound) => ("ENOENT", "no such file or directory"),
            (_, std::io::ErrorKind::NotADirectory) => ("ENOTDIR", "not a directory"),
            (_, std::io::ErrorKind::ReadOnlyFilesystem) => ("EROFS", "read-only file system"),
            (Some(1), _) => ("EPERM", "operation not permitted"),
            _ => ("EACCES", "permission denied"),
        };
        format!("{code}: {description}, access '{path}'")
    })
}

/// Checks that the Git folder is writable and not locked by another Git process. This does
/// not prove that refs or the remote can be written.
pub fn check_local_git_write(host: &Host) -> DiagnosticResult {
    let mut result = DiagnosticResult::failing("Local .git write");
    let outcome = exec_git(&["rev-parse", "--absolute-git-dir"], host).and_then(|(stdout, _)| {
        let git_dir = js::trim(&stdout).to_string();
        let flavor = host.flavor();
        if std::fs::metadata(flavor.join(&[&git_dir, "index.lock"])).is_ok() {
            return Ok(false);
        }
        check_writable(&flavor.resolve(&host.cwd, &[&git_dir]))?;
        Ok(true)
    });
    match outcome {
        Ok(false) => {
            result.blocker =
                Some("Git index.lock exists (git process might be running)".to_string());
        }
        Ok(true) => {
            result.status = DiagnosticStatus::Partial;
            result.evidence =
                "Git directory is writable; ref and remote write capability were not tested."
                    .to_string();
        }
        Err(message) => {
            result.blocker = Some("Git directory is unavailable or not writable.".to_string());
            result.evidence = message;
        }
    }
    result
}

/// Picks the publishing flow the evidence allows, without running anything.
pub fn classify_diagnostics(
    repo: Option<&RepoIdentity>,
    gh_cli: &DiagnosticResult,
    local_git: &DiagnosticResult,
    local_git_write: &DiagnosticResult,
    connector: &DiagnosticResult,
) -> RecommendedFlow {
    if repo.is_none_or(|repo| repo.provider != RepoProvider::Github) {
        return RecommendedFlow::CannotPublish;
    }
    let gh_cli_ok = gh_cli.status == DiagnosticStatus::Pass;
    let git_remote_ok = local_git.status == DiagnosticStatus::Pass;
    let git_write_ok = local_git_write.status == DiagnosticStatus::Pass
        || (local_git_write.status == DiagnosticStatus::Partial
            && local_git_write.blocker.is_none());
    let connector_ok = connector.status == DiagnosticStatus::Pass
        || (connector.status == DiagnosticStatus::Partial
            && !connector
                .blocker
                .as_deref()
                .is_some_and(|blocker| blocker.contains("auth")));

    if gh_cli_ok && git_remote_ok && git_write_ok {
        return RecommendedFlow::LocalGitAndGhCli;
    }
    if connector_ok {
        if git_write_ok && git_remote_ok {
            return RecommendedFlow::LocalGitAndConnector;
        }
        return RecommendedFlow::ConnectorOnly;
    }
    RecommendedFlow::CannotPublish
}

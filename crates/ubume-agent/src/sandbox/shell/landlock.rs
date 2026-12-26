//! Confining a command with Landlock, on Linux machines where `bwrap` cannot be used.
//! Reference: `node-addon-landlock-run`, a small C program with the same arguments, messages
//! and exit code. Here this program does it itself, started with [`LAUNCH_ARGUMENT`].

use std::ffi::OsString;
use std::io::Write;
use std::process::ExitCode;

use crate::sandbox::{SandboxMode, SandboxPolicy, sys};

/// The argument that makes this program confine itself and become another program.
pub(super) const LAUNCH_ARGUMENT: &str = "--ubume-landlock-run";

/// What every message of the launcher starts with.
pub(super) const NAME: &str = "landlock-run";

/// Exit code of every failure of the launcher itself.
pub(super) const FAILURE_EXIT: u8 = 125;

/// The launcher's message on a kernel that governs only a part of the rules. The command runs.
pub(super) const PARTIAL_NOTE: &str = "landlock-run: partial enforcement (older Landlock ABI)";

/// The launcher's arguments for `policy`, up to the `--` before the command.
pub(super) fn grants(policy: &SandboxPolicy) -> Vec<String> {
    let mut arguments = vec!["--ro", "/", "--rw", "/dev/null"];
    if policy.mode == SandboxMode::WorkspaceWrite {
        arguments.extend(["--rw", "/tmp", "--rw", &policy.workspace_root]);
    }
    arguments.into_iter().map(str::to_string).collect()
}

/// What the launcher was asked to do.
#[derive(Debug, PartialEq, Eq)]
enum Request {
    /// Say whether the kernel can confine at all.
    Probe,
    Run {
        read_only: Vec<OsString>,
        read_write: Vec<OsString>,
        program: OsString,
        arguments: Vec<OsString>,
    },
}

/// Reads the arguments after [`LAUNCH_ARGUMENT`].
fn parse(arguments: &[OsString]) -> Result<Request, String> {
    let usage = |message: String| format!("usage error: {message}");
    let mut read_only = Vec::new();
    let mut read_write = Vec::new();
    let mut index = 0;
    while let Some(argument) = arguments.get(index) {
        if argument == "--probe" {
            if arguments.len() != 1 {
                return Err(usage("--probe takes no other arguments".into()));
            }
            return Ok(Request::Probe);
        } else if argument == "--ro" || argument == "--rw" {
            let name = argument.to_string_lossy();
            let path = arguments
                .get(index + 1)
                .ok_or_else(|| usage(format!("{name} requires a path")))?;
            if argument == "--ro" {
                read_only.push(path.clone());
            } else {
                read_write.push(path.clone());
            }
            index += 2;
        } else if argument == "--" {
            if let Some((program, rest)) = arguments[index + 1..].split_first() {
                return Ok(Request::Run {
                    read_only,
                    read_write,
                    program: program.clone(),
                    arguments: rest.to_vec(),
                });
            }
            break;
        } else {
            let unknown = argument.to_string_lossy();
            return Err(usage(format!("unknown argument: {unknown}")));
        }
    }
    Err(usage("missing `-- <argv>...` command".into()))
}

/// The system's own words for `error`, without the number the standard library adds.
pub(in crate::sandbox) fn system_text(error: &std::io::Error) -> String {
    let text = error.to_string();
    match (error.raw_os_error(), text.rfind(" (os error ")) {
        (Some(_), Some(end)) => text[..end].to_string(),
        _ => text,
    }
}

/// Confines this process as `arguments` say and becomes the command they name. Returns only
/// when that fails, or after a probe: the command never runs unconfined.
///
/// Must be called before the process starts any thread, because only the calling thread is
/// confined.
pub(super) fn launch(arguments: &[OsString]) -> ExitCode {
    let fail = |message: &str| {
        let _ = writeln!(std::io::stderr(), "{NAME}: {message}");
        ExitCode::from(FAILURE_EXIT)
    };
    match parse(arguments) {
        Err(message) => fail(&message),
        // Only confining this process shows whether the kernel really enforces the rules.
        Ok(Request::Probe) => match sys::restrict_files(&["/".into()], &[]) {
            Err(message) => fail(&message),
            Ok(complete) => {
                let state = if complete {
                    "fully enforced"
                } else {
                    "partially enforced (older ABI)"
                };
                let _ = writeln!(std::io::stdout(), "landlock: {state}");
                ExitCode::SUCCESS
            }
        },
        Ok(Request::Run {
            read_only,
            read_write,
            program,
            arguments,
        }) => match sys::restrict_files(&read_only, &read_write) {
            Err(message) => fail(&message),
            Ok(complete) => {
                if !complete {
                    let _ = writeln!(std::io::stderr(), "{PARTIAL_NOTE}");
                }
                let error = sys::replace_process(&program, &arguments);
                fail(&format!("exec failed: {}", system_text(&error)))
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(arguments: &[&str]) -> Result<Request, String> {
        let arguments: Vec<OsString> = arguments.iter().map(OsString::from).collect();
        parse(&arguments)
    }

    #[test]
    fn everything_after_the_separator_is_the_command() {
        let run = parsed(&["--ro", "/", "--rw", "/a b", "--", "bash", "-c", "--rw"]);
        assert_eq!(
            run,
            Ok(Request::Run {
                read_only: vec!["/".into()],
                read_write: vec!["/a b".into()],
                program: "bash".into(),
                arguments: vec!["-c".into(), "--rw".into()],
            })
        );
        assert_eq!(parsed(&["--probe"]), Ok(Request::Probe));
    }

    #[test]
    fn anything_unclear_is_refused() {
        for (arguments, message) in [
            (&[][..], "usage error: missing `-- <argv>...` command"),
            (&["--"], "usage error: missing `-- <argv>...` command"),
            (&["--ro"], "usage error: --ro requires a path"),
            (&["--rw", "/", "--rw"], "usage error: --rw requires a path"),
            (
                &["--probe", "--"],
                "usage error: --probe takes no other arguments",
            ),
            (
                &["--ro", "/", "--probe"],
                "usage error: --probe takes no other arguments",
            ),
            (&["bash"], "usage error: unknown argument: bash"),
        ] {
            assert_eq!(parsed(arguments), Err(message.to_string()), "{arguments:?}");
        }
    }

    #[test]
    fn the_system_text_has_no_number() {
        let error = std::io::Error::from_raw_os_error(2);
        assert!(!system_text(&error).contains("os error"));
        assert_eq!(system_text(&std::io::Error::other("plain")), "plain");
    }
}

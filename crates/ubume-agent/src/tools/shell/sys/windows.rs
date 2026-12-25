use std::fs::{File, OpenOptions};
use std::io::{self, Read};
use std::process::{Child, Command, ExitStatus, Stdio};

use super::super::process::Ending;

pub(in super::super) fn spawn(command: &mut Command) -> io::Result<Child> {
    command.spawn()
}

/// Ends the process `pid` and everything it started. Windows has no gentler way, so both
/// steps are the same.
pub(in super::super) fn end_group(pid: u32, exited: bool, _force: bool) {
    if exited {
        return;
    }
    let _ = Command::new("taskkill")
        .args(["/PID", &pid.to_string(), "/T", "/F"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

pub(in super::super) fn group_alive(_pid: u32, exited: bool, _zombies: bool) -> bool {
    !exited
}

/// Node gives an exit code without a sign.
pub(in super::super) fn ending(status: ExitStatus) -> Ending {
    Ending {
        exit_code: status.code().map(|code| i64::from(code.cast_unsigned())),
        signal: None,
    }
}

pub(in super::super) trait Pipe {}
impl<P> Pipe for P {}

/// A read cannot be given up here: the thread stays until the pipe closes, and what it then
/// reads is thrown away.
#[derive(Clone)]
pub(in super::super) struct Stop;
pub(in super::super) struct Stopper;

// Dropped to stop the readers, as on the other systems; here nothing comes of it.
impl Drop for Stopper {
    fn drop(&mut self) {}
}

pub(in super::super) fn stop_pair() -> io::Result<(Stop, Stopper)> {
    Ok((Stop, Stopper))
}

pub(in super::super) fn read_unless_stopped<P: Read + Pipe>(
    pipe: &mut P,
    _stop: &Stop,
    piece: &mut [u8],
) -> Option<usize> {
    match pipe.read(piece) {
        Ok(0) | Err(_) => None,
        Ok(length) => Some(length),
    }
}

/// The temporary folder is the user's own.
pub(in super::super) fn create_private_dir(path: &str) -> io::Result<()> {
    std::fs::create_dir(path)
}

pub(in super::super) fn create_private_file(path: &str) -> io::Result<File> {
    OpenOptions::new().write(true).create_new(true).open(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_and_what_it_started_are_ended() {
        let mut command = Command::new("cmd");
        command
            .args(["/C", "ping -n 30 127.0.0.1"])
            .stdout(Stdio::null());
        let mut child = spawn(&mut command).unwrap();
        end_group(child.id(), false, false);
        assert_ne!(ending(child.wait().unwrap()).exit_code, Some(0));
    }
}

//! Windows process specifics.

use std::fs::File;
use std::io;
use std::os::windows::io::OwnedHandle;
use std::path::Path;
use std::process::{ChildStderr, ChildStdout, Command, ExitStatus};

use super::Signal;

/// Windows children are stopped with `taskkill /T`, which follows the tree, so no group is
/// needed.
pub(crate) fn start_new_process_group(_command: &mut Command) {}

/// Reads a child's standard output (0) and standard error (1) until both close, on a thread for
/// each: anonymous pipes cannot be waited for together. A thread stops early when `deliver`
/// returns false.
pub(crate) fn read_outputs(
    stdout: ChildStdout,
    stderr: ChildStderr,
    deliver: &(dyn Fn(usize, Vec<u8>) -> bool + Sync),
) {
    super::read_on_threads(
        [OwnedHandle::from(stdout), stderr.into()].map(File::from),
        deliver,
    );
}

/// Windows processes are not ended by signals.
pub(crate) fn exit_signal(_status: &ExitStatus) -> Option<String> {
    None
}

/// Windows has no execute permission: anything that exists may be run, which is also what the
/// reference's `access(X_OK)` reports there.
pub(crate) fn can_execute(path: &Path) -> bool {
    std::fs::metadata(path).is_ok()
}

/// Creates one directory; fails when it exists. Its access comes from the parent folder.
pub(crate) fn create_private_dir(path: &Path) -> io::Result<()> {
    std::fs::create_dir(path)
}

/// Windows has no signals: trees are stopped with `taskkill` by the caller.
pub(crate) fn send_signal(_pid: u32, _group: bool, _signal: Signal) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

/// Whether `path` exists and is not marked read-only.
pub(crate) fn check_write_access(path: &Path) -> io::Result<()> {
    if std::fs::metadata(path)?.permissions().readonly() {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(())
}

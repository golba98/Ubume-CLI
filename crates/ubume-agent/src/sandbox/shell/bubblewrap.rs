//! Confining a command with `bwrap`, on Linux.

use crate::sandbox::{SandboxMode, SandboxPolicy};

/// The program that builds the confined view of the files.
pub(super) const PROGRAM: &str = "bwrap";

/// The arguments for `policy`, up to the `--` before the command. Everything is mounted
/// read-only; `workspace-write` adds an empty `/tmp` of the command's own and the workspace.
pub(super) fn profile(policy: &SandboxPolicy) -> Vec<String> {
    let mut arguments = vec![
        "--ro-bind",
        "/",
        "/",
        "--dev",
        "/dev",
        "--unshare-pid",
        "--proc",
        "/proc",
        "--die-with-parent",
    ];
    let workspace = &policy.workspace_root;
    if policy.mode == SandboxMode::WorkspaceWrite {
        arguments.extend(["--tmpfs", "/tmp", "--bind", workspace, workspace]);
    }
    arguments.into_iter().map(str::to_string).collect()
}

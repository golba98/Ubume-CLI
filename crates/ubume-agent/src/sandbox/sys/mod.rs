//! What the shell sandbox asks the operating system: on Linux to confine this process and become
//! another program, on Windows to start a program that may write to a few folders only.

/// What a launcher prints when the kernel cannot confine it.
pub(crate) const NOT_ENFORCED: &str =
    "landlock is not enforced by this kernel (ABI unsupported or disabled)";

/// The answer of a system without restricted tokens.
#[cfg(unix)]
const ONLY_ON_WINDOWS: &str = "restricted tokens exist only on Windows";

#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub(crate) use unix::{
    allow_writes, can_enter, replace_process, restrict_files, revoke_writes, run_restricted,
};

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub(crate) use windows::{
    allow_writes, can_enter, replace_process, restrict_files, revoke_writes, run_restricted,
};

//! What the shell tools ask the operating system: a process group of a command's own, ending
//! it, reading a pipe that can be given up, and files only this user can read.

#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub(super) use unix::{
    Pipe, Stop, Stopper, create_private_dir, create_private_file, end_group, ending, group_alive,
    read_unless_stopped, spawn, stop_pair,
};

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub(super) use windows::{
    Pipe, Stop, Stopper, create_private_dir, create_private_file, end_group, ending, group_alive,
    read_unless_stopped, spawn, stop_pair,
};

//! Starting programs and making pipes, one at a time.
//!
//! macOS has no way to make a pipe that other programs do not inherit from the first moment on:
//! it is made, then marked. A program that another thread starts in between keeps its ends
//! open, and whoever reads to the end of the pipe waits for that program as well: a command
//! that takes a second then seems to run as long as the server started beside it. So whatever
//! starts a program or makes a pipe does it here.

use std::io::{self, PipeReader, PipeWriter};
use std::process::{Child, Command};
use std::sync::{Mutex, MutexGuard, PoisonError};

fn alone() -> MutexGuard<'static, ()> {
    static STARTING: Mutex<()> = Mutex::new(());
    STARTING.lock().unwrap_or_else(PoisonError::into_inner)
}

/// [`Command::spawn`], while nobody else starts a program or makes a pipe.
pub fn spawn(command: &mut Command) -> io::Result<Child> {
    let _alone = alone();
    command.spawn()
}

/// [`io::pipe`], while nobody else starts a program.
pub fn pipe() -> io::Result<(PipeReader, PipeWriter)> {
    let _alone = alone();
    io::pipe()
}

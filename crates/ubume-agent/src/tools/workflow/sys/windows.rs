//! The engine starts nothing, so ending its process ends all of it. The standard library marks
//! no other handle of ours as inheritable.

use std::process::{Child, Command};

pub(in super::super) fn isolate(_command: &mut Command) {}

pub(in super::super) fn kill(child: &mut Child) {
    let _ = child.kill();
}

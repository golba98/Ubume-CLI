//! Programs that are started at the same moment do not get each other's pipes. A file of its
//! own, because it only holds when everything in the process starts its programs the same way.

#![cfg(unix)]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;

use ubume_core::Host;
use ubume_core::process::command_runner::{CommandSpec, CommandStreamHandlers, run_command};
use ubume_core::process::start;

/// How many files a program has open that is started now.
fn open_files() -> usize {
    let spec = CommandSpec {
        executable: "/bin/ls".to_string(),
        args: vec!["/dev/fd/".to_string()],
        cwd: "/".to_string(),
        ..CommandSpec::default()
    };
    let host = Host::new(
        ubume_core::Platform::current(),
        ubume_core::Env::default(),
        "/",
        "/",
    );
    let listed = run_command(spec, CommandStreamHandlers::default(), &host)
        .unwrap()
        .wait();
    assert_eq!(listed.exit_code, Some(0), "{}", listed.stderr);
    listed.stdout.lines().count()
}

#[test]
fn programs_started_together_do_not_inherit_each_others_pipes() {
    let alone = open_files();
    let done = Arc::new(AtomicBool::new(false));
    let pipes = {
        let done = Arc::clone(&done);
        thread::spawn(move || {
            while !done.load(Ordering::Relaxed) {
                drop(start::pipe().unwrap());
                thread::yield_now();
            }
        })
    };
    let starters: Vec<_> = (0..8)
        .map(|_| thread::spawn(|| (0..60).map(|_| open_files()).collect::<Vec<_>>()))
        .collect();
    let together: Vec<usize> = starters
        .into_iter()
        .flat_map(|starter| starter.join().unwrap())
        .collect();
    done.store(true, Ordering::Relaxed);
    pipes.join().unwrap();
    let more = together.iter().filter(|open| **open > alone).count();
    assert_eq!(more, 0, "of {} had someone else's pipe", together.len());
}

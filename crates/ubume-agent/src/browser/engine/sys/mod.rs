//! Starting Chromium with the two pipes of `--remote-debugging-pipe`, and ending it with
//! everything it started.
//!
//! Chromium reads commands from descriptor 3 and writes to descriptor 4. Nothing else of this
//! process reaches it, and it leads a group (a job on Windows) of its own, so that ending the
//! group ends every process it started.

use std::io::{Read, Write};

/// What to start.
pub(super) struct Spawn<'a> {
    pub program: &'a str,
    pub args: &'a [String],
    pub env: &'a [(String, String)],
}

/// A started Chromium and this side of its pipes.
pub(super) struct Spawned {
    pub process: Process,
    /// Commands go here (the child's descriptor 3).
    pub to_child: Box<dyn Write + Send>,
    /// Replies and events come from here (the child's descriptor 4).
    pub from_child: Box<dyn Read + Send>,
    /// The child's standard error.
    pub errors: Box<dyn Read + Send>,
}

#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub(super) use unix::{Process, create_private_dir, spawn};

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub(super) use windows::{Process, create_private_dir, spawn};

#[cfg(all(test, unix))]
mod tests {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::time::Duration;

    use super::*;

    fn shell(script: &str) -> Spawned {
        let args = ["-c".to_string(), script.to_string()];
        spawn(&Spawn {
            program: "/bin/sh",
            args: &args,
            env: &[("MARK".to_string(), "here".to_string())],
        })
        .expect("sh starts")
    }

    #[test]
    fn the_child_talks_on_descriptors_three_and_four_and_has_no_others() {
        // Descriptors that are not marked to close on exec, as a library might leave one,
        // far above the ones the child is given, whatever else is open here.
        // SAFETY: duplicating standard error makes new descriptors that this test owns.
        let leaked = [100, 200].map(|from| unsafe { libc::fcntl(2, libc::F_DUPFD, from) });
        assert!(leaked[0] >= 100 && leaked[1] >= 200);
        let mut child = shell(&format!(
            "read line <&3; echo \"got $line $MARK\" >&4; \
             for n in {} {}; do if [ -e /dev/fd/$n ]; then echo open $n >&4; fi; done; \
             for n in 3 4; do [ -e /dev/fd/$n ] && echo has $n >&4; done; echo end >&4",
            leaked[0], leaked[1]
        ));
        for descriptor in leaked {
            // SAFETY: each was made above and is closed once.
            unsafe { libc::close(descriptor) };
        }
        child.to_child.write_all(b"hello\n").expect("written");
        let lines: Vec<String> = BufReader::new(child.from_child)
            .lines()
            .map(|line| line.expect("text"))
            .collect();
        assert_eq!(lines, ["got hello here", "has 3", "has 4", "end"]);
        assert!(child.process.wait(Duration::from_secs(10)));
        child.process.end();
    }

    #[test]
    fn ending_the_process_ends_what_it_started() {
        let mut child = shell("sleep 30 & echo $! >&4; wait");
        let mut line = String::new();
        BufReader::new(&mut child.from_child)
            .read_line(&mut line)
            .expect("the number of the sleeper");
        let sleeper: libc::pid_t = line.trim().parse().expect("a number");
        assert!(!child.process.wait(Duration::from_millis(20)));
        child.process.end();
        let mut rest = Vec::new();
        child
            .from_child
            .read_to_end(&mut rest)
            .expect("the pipe ends");
        for _ in 0..200 {
            // SAFETY: signal 0 sends nothing; it only asks whether the process is there.
            if unsafe { libc::kill(sleeper, 0) } != 0 {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("the sleeper {sleeper} is still there");
    }

    #[test]
    fn a_program_that_does_not_exist_is_an_error() {
        let started = spawn(&Spawn {
            program: "/nowhere/chromium",
            args: &[],
            env: &[],
        });
        assert!(started.is_err());
    }

    #[test]
    fn a_private_folder_is_for_its_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let folder = tempfile::tempdir().expect("a folder");
        let path = folder.path().join("profile");
        create_private_dir(&path).expect("created");
        let mode = std::fs::metadata(&path).expect("read").permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
        assert!(create_private_dir(&path).is_err());
    }
}

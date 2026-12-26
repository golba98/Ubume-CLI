//! `exec` with a model the provider does not offer: the failure starts a refresh of the model
//! list in the background. The message is printed at once, the process then stays until the
//! refreshed list is saved, and an interrupt ends that last wait.
//!
//! The fake AGY tool holds its second listing open until the test releases it, so the order is
//! observed, not timed. With `UBUME_TS_ORACLE` set the reference goes through the same steps.
#![cfg(unix)]

mod e2e_headless;

use std::fs;
use std::io::Read;
use std::os::unix::process::ExitStatusExt;
use std::process::{Child, ExitStatus, Stdio};
use std::sync::{Arc, Mutex};

use e2e_headless::{AGY_FIXTURE, Program, Sandbox, signal, wait_until};
use ubume_testkit::oracle_dir;

/// A started `exec` whose background refresh the fake tool is holding open.
struct Held {
    sandbox: Sandbox,
    child: Child,
    output: Arc<Mutex<String>>,
}

impl Held {
    fn start(program: Program, json: bool) -> Held {
        let mut sandbox = Sandbox::new();
        let root = sandbox.root().display().to_string();
        let agy = sandbox.write_executable("fakes/agy-fixture", AGY_FIXTURE);
        // The hold ends by itself after a while, so a failed test leaves nothing running.
        let held = sandbox.write_executable(
            "fakes/agy",
            &format!(
                "#!/bin/sh
if [ \"$1\" = models ]; then
  if [ -e '{root}/listed' ]; then
    : > '{root}/refreshing'
    tries=0
    while [ ! -e '{root}/release' ] && [ $tries -lt 600 ]; do sleep 0.05; tries=$((tries + 1)); done
  fi
  : > '{root}/listed'
fi
exec '{}' \"$@\"
",
                agy.display()
            ),
        );
        sandbox
            .env
            .set("AGY_EXECUTABLE", &held.display().to_string());
        sandbox
            .env
            .set("UBUME_TEST_AGY_LOG", &format!("{root}/agy.jsonl"));
        sandbox.prepend_path(&sandbox.root().join("fakes"));
        let mut args = vec![
            "exec",
            "--provider",
            "google",
            "--model",
            "unknown",
            "hello",
        ];
        if json {
            args.push("--json");
        }
        let mut child = sandbox
            .command(program, &args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("the program starts");
        let output = Arc::new(Mutex::new(String::new()));
        let stream: Box<dyn Read + Send> = if json {
            Box::new(child.stdout.take().expect("stdout"))
        } else {
            Box::new(child.stderr.take().expect("stderr"))
        };
        collect(stream, Arc::clone(&output));
        let held = Held {
            sandbox,
            child,
            output,
        };
        let refreshing = held.sandbox.root().join("refreshing");
        wait_until("the background refresh to start", || refreshing.exists());
        held
    }

    /// The failure is on screen while the refresh is still held open.
    fn message_is_out_while_the_refresh_runs(&mut self) {
        wait_until("the failure message", || {
            let output = self.output.lock().expect("the output");
            output.contains("unknown") && output.ends_with('\n')
        });
        assert!(
            self.child
                .try_wait()
                .expect("the child is polled")
                .is_none(),
            "the process stays for the refresh"
        );
        assert!(!self.sandbox.root().join("release").exists());
    }

    fn end(&mut self) -> ExitStatus {
        let mut status = None;
        wait_until("the program to end", || {
            status = self.child.try_wait().expect("the child is polled");
            status.is_some()
        });
        status.expect("an exit status")
    }

    fn release(&self) {
        fs::write(self.sandbox.root().join("release"), "").expect("the refresh is released");
    }

    fn saved_models(&self) -> Option<String> {
        fs::read_to_string(self.sandbox.root().join("home/.ubume-model-cache.json")).ok()
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        let _ = fs::write(self.sandbox.root().join("release"), "");
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn collect(mut stream: Box<dyn Read + Send>, output: Arc<Mutex<String>>) {
    std::thread::spawn(move || {
        let mut chunk = [0; 4096];
        while let Ok(count @ 1..) = stream.read(&mut chunk) {
            output
                .lock()
                .expect("the output")
                .push_str(&String::from_utf8_lossy(&chunk[..count]));
        }
    });
}

fn prints_first_then_saves(program: Program, json: bool) {
    let mut held = Held::start(program, json);
    held.message_is_out_while_the_refresh_runs();
    assert_eq!(held.saved_models(), None);
    held.release();
    let status = held.end();
    assert!(matches!(status.code(), Some(1..)), "{status:?}");
    let saved = held.saved_models().expect("the refreshed list is saved");
    assert!(saved.contains("gemini-fixture-high"), "{saved}");
}

fn an_interrupt_ends_the_wait(program: Program) {
    let mut held = Held::start(program, false);
    held.message_is_out_while_the_refresh_runs();
    assert!(signal("INT", held.child.id()));
    let status = held.end();
    // The reference's launcher dies by the signal, which a shell reports as 130 too.
    assert!(
        status.code() == Some(130) || status.signal() == Some(2),
        "{status:?}"
    );
    assert!(
        !held.sandbox.root().join("release").exists(),
        "the refresh was still held"
    );
    assert_eq!(held.saved_models(), None);
}

#[test]
fn the_message_is_printed_before_the_refresh_has_finished() {
    prints_first_then_saves(Program::Port, false);
}

#[test]
fn the_envelope_is_printed_before_the_refresh_has_finished() {
    prints_first_then_saves(Program::Port, true);
}

#[test]
fn an_interrupt_ends_the_last_wait_for_the_refresh() {
    an_interrupt_ends_the_wait(Program::Port);
}

#[test]
fn the_reference_goes_through_the_same_steps() {
    let Some(oracle) = oracle_dir() else {
        return;
    };
    prints_first_then_saves(Program::Reference(&oracle), false);
    prints_first_then_saves(Program::Reference(&oracle), true);
    an_interrupt_ends_the_wait(Program::Reference(&oracle));
}

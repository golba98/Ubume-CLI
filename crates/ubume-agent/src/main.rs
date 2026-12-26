//! Runs the local agent runtime by itself, for the tests that compare it with the harness. The
//! shipped application starts it from the `ubume` binary.

use std::process::ExitCode;

use ubume_agent::sandbox::shell::launcher;
use ubume_agent::tools::workflow::engine::{self, ENGINE_ARGUMENT};
use ubume_core::computer_use::browser::BROWSER_WORKER_ARGUMENT;

fn main() -> ExitCode {
    let arguments: Vec<_> = std::env::args_os().skip(1).collect();
    if let Some(code) = launcher(&arguments) {
        return code;
    }
    ubume_core::raise_open_files_limit();
    // The runtime starts this program like this for the script of a workflow.
    if arguments == [ENGINE_ARGUMENT] {
        return engine::serve();
    }
    if arguments == [BROWSER_WORKER_ARGUMENT] {
        return ubume_agent::browser::run_worker();
    }
    ubume_agent::server::run()
}

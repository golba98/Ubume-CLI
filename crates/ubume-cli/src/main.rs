//! The ubume binary.

use std::ffi::OsString;
use std::io::Write;
use std::process::ExitCode;

use ubume_agent::sandbox::shell::launcher as sandbox_launcher;
use ubume_agent::tools::workflow::engine::ENGINE_ARGUMENT;
use ubume_cli::browser_install;
use ubume_cli::cli;
use ubume_cli::guard;
use ubume_cli::interactive::{self, Preflight};
use ubume_cli::launcher::{self, Entry, Outcome, Terminals};
use ubume_cli::start;
use ubume_core::Host;
use ubume_core::clock::{Clock, SystemClock};
use ubume_core::computer_use::browser::BROWSER_WORKER_ARGUMENT;
use ubume_core::provider_runtime::local_harness::runtime::NATIVE_RUNTIME_ARGUMENT;
use ubume_term::sys::{Stream, is_tty};

/// Writes text to a standard stream. A closed pipe on the other end is not an error worth
/// reporting: there is nobody left to report it to.
fn emit(mut stream: impl Write, text: &str) {
    let _ = stream.write_all(text.as_bytes());
    let _ = stream.flush();
}

fn main() -> ExitCode {
    // The local runtime starts commands through this program where nothing else can confine
    // them. This has to come first: only the thread that asks for it is confined.
    let arguments: Vec<OsString> = std::env::args_os().skip(1).collect();
    if let Some(code) = sandbox_launcher(&arguments) {
        return code;
    }
    ubume_core::raise_open_files_limit();
    // The local runtime starts this program like this for the script of a workflow. That process
    // is given no environment but a time zone and touches nothing, so there is no sandbox to ask
    // for.
    if arguments == [ENGINE_ARGUMENT] {
        return ubume_agent::tools::workflow::engine::serve();
    }
    // Ubume starts itself like this to drive a local model's browser. The worker gets a chosen
    // environment and a temporary folder of its own; the only other folder it writes to is the
    // one for pictures that a running application names.
    if arguments == [BROWSER_WORKER_ARGUMENT] {
        return ubume_agent::browser::run_worker();
    }
    let argv: Vec<String> = std::env::args_os()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    let host = Host::current();
    // Ubume starts itself like this to run a local model's turns in a process of their own.
    if argv.get(1..) == Some(&[NATIVE_RUNTIME_ARGUMENT.to_string()]) {
        if let Some(refusal) = guard::refusal(&host.env) {
            emit(std::io::stderr(), &refusal);
            return ExitCode::from(1);
        }
        return ubume_agent::server::run();
    }
    let terminals = Terminals {
        stdin: is_tty(Stream::Stdin),
        stdout: is_tty(Stream::Stdout),
        stderr: is_tty(Stream::Stderr),
    };
    let launch = match launcher::plan(argv.get(1..).unwrap_or_default(), &host, terminals) {
        Outcome::Exit {
            code,
            stdout,
            stderr,
        } => {
            emit(std::io::stdout(), &stdout);
            emit(std::io::stderr(), &stderr);
            return ExitCode::from(code);
        }
        Outcome::BrowserInstall => {
            if let Some(refusal) = guard::refusal(&host.env) {
                emit(std::io::stderr(), &refusal);
                return ExitCode::from(1);
            }
            let code = browser_install::run(&host).unwrap_or_else(|message| {
                emit(std::io::stderr(), &message);
                1
            });
            return ExitCode::from(code);
        }
        Outcome::Launch(launch) => launch,
    };
    if let Some(refusal) = guard::refusal(&host.env) {
        emit(std::io::stderr(), &refusal);
        return ExitCode::from(1);
    }
    if let Some(line) = launcher::debug_launch_line(&launch, &host.env, terminals, &argv) {
        emit(std::io::stderr(), &line);
    }
    let executable = start::own_path();
    let package_root = start::package_root(&executable);
    let mut host = host;
    let epoch = launcher::timing_epoch(&host.env, SystemClock.now_ms());
    launcher::apply_environment(
        &mut host.env,
        &launch,
        terminals,
        &executable,
        &package_root,
        epoch,
    );
    if launch.entry == Entry::Headless {
        let code = cli::run_process_command(host, &launch.args);
        return ExitCode::from(u8::try_from(code).unwrap_or(1));
    }
    match interactive::preflight(&launch.args, &host.env, host.platform, terminals) {
        Preflight::Refuse { stderr } => {
            emit(std::io::stderr(), &stderr);
            ExitCode::from(interactive::REFUSED_EXIT_CODE)
        }
        Preflight::Proceed(checked) => {
            emit(std::io::stderr(), &checked.stderr);
            ExitCode::from(start::run_interface(
                *checked,
                host,
                &launch.args,
                &package_root,
            ))
        }
    }
}

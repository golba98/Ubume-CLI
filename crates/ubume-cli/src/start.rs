//! Running the interface on the process's terminal: a port of the part of the reference's
//! `src/index.tsx` that does things, around the decisions of [`interactive`](crate::interactive).
//!
//! The keyboard and the signals are each read by a thread that lives as long as the process.
//! What they bring goes to the running application, or, while another session has the
//! terminal after a move to another workspace, signals go on to that session.

use std::cell::RefCell;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex, PoisonError};

use ubume_core::clock::SystemClock as WallClock;
use ubume_core::config::launch_args::{LaunchArgs, parse_launch_args};
use ubume_core::config::settings::APP_VERSION;
use ubume_core::env::Env;
use ubume_core::http::SystemHttp;
use ubume_core::perf::{self, bench_trace, render_debug, resize_trace};
use ubume_core::provider_runtime::registry::ProviderRegistry;
use ubume_core::terminal::startup_graphics::{StartupGraphicsChannel, StartupGraphicsOptions};
use ubume_core::terminal::terminal_title::build_terminal_title_sequence;
use ubume_core::workspace::launch_context::ResolveLaunchContextOptions;
use ubume_core::workspace::workspace_handoff::{
    HandoffSignal, WorkspaceHandoff, run_workspace_handoff, signal_handoff_child,
};
use ubume_core::{Host, Platform};
use ubume_term::sys::{self, InputReader, Signal};
use ubume_term::{ColorProfile, EnvVars, RenderOptions, stream_color_bits};
use ubume_ui::layout::create_terminal_viewport;

use crate::app::App;
use crate::app::state::app_state::{Output, Startup};
use crate::interactive::{self, Checked};
use crate::runtime::driver::SystemClock;
use crate::runtime::event_loop::{Cx, Exit, LoopClock, Message, Poster, run};
use crate::runtime::screen::{SharedGraphics, install_fatal_hook};
use crate::runtime::terminal::{ProcessTerminal, Terminal};

/// The exit code when the terminal could not be used.
const FAILED: u8 = 1;

/// Who hears from the terminal and the system.
enum Listener {
    Nobody,
    Application(Poster<App>),
    /// The session that has the terminal, by its process.
    Session(u32),
}

type Shared = Arc<Mutex<Listener>>;

fn listen(shared: &Shared, listener: Listener) {
    *shared.lock().unwrap_or_else(PoisonError::into_inner) = listener;
}

struct Vars<'a>(&'a Env);

impl EnvVars for Vars<'_> {
    fn var(&self, name: &str) -> Option<&str> {
        self.0.get(name)
    }
}

/// Runs the interface until the user leaves it. `args` are the application's
/// arguments.
/// Returns the exit code.
pub fn run_interface(checked: Checked, host: Host, args: &[String], package_root: &str) -> u8 {
    perf::install_from_host(&host);
    bench_trace::startup_mark_process_start();
    bench_trace::startup_mark("start-app", None);
    render_debug::configure(&host);
    install_fatal_hook();

    let shared: Shared = Arc::new(Mutex::new(Listener::Nobody));
    let reader = match start_listening(&shared) {
        Ok(reader) => Arc::new(reader),
        Err(error) => return failed(&error),
    };
    let host = Arc::new(host);
    let mut launch_args = checked.launch_args;
    loop {
        let session = Session {
            host: &host,
            args,
            package_root,
            kitty_keyboard: checked.kitty_keyboard,
        };
        let (exit, handoff) = session.run(launch_args.clone(), &shared, &reader);
        listen(&shared, Listener::Nobody);
        resize_trace::flush_resize_trace();
        bench_trace::flush_bench_trace();
        let code = match exit {
            Ok(Exit::Code(code)) => code,
            Ok(Exit::Idle) => 0,
            Err(error) => return failed(&error),
        };
        let Some(handoff) = handoff else {
            return code;
        };
        // No other session may compete with the old keyboard reader or the terminal's modes:
        // both are given back by now.
        let started = run_workspace_handoff(&handoff.plan, |pid| {
            listen(&shared, Listener::Session(pid));
        });
        listen(&shared, Listener::Nobody);
        match started {
            Ok(code) => return u8::try_from(code).unwrap_or(FAILED),
            Err(error) => {
                complain(&interactive::relaunch_failure_message(&error));
                let args =
                    interactive::return_args(&launch_args, handoff.return_resume_id.as_deref());
                match parse_launch_args(&args) {
                    Ok(parsed) => launch_args = parsed,
                    Err(error) => {
                        complain(&format!("{error}\n"));
                        return FAILED;
                    }
                }
            }
        }
    }
}

fn complain(text: &str) {
    let _ = io::stderr().write_all(text.as_bytes());
}

fn failed(error: &io::Error) -> u8 {
    complain(&format!("Error: {error}\n"));
    FAILED
}

fn start_listening(shared: &Shared) -> io::Result<InputReader> {
    let signals = Arc::clone(shared);
    sys::watch_signals(move |signal| {
        match &*signals.lock().unwrap_or_else(PoisonError::into_inner) {
            Listener::Application(application) => {
                application.send(Message::Signal(signal));
            }
            Listener::Session(pid) => match signal {
                Signal::Interrupt => signal_handoff_child(*pid, HandoffSignal::Interrupt),
                Signal::Terminate => signal_handoff_child(*pid, HandoffSignal::Terminate),
                _ => {}
            },
            // Between two sessions there is nothing to clean up.
            Listener::Nobody => {
                if matches!(signal, Signal::Interrupt | Signal::Terminate) {
                    std::process::exit(i32::from(interactive::SIGNAL_EXIT_CODE));
                }
            }
        }
    })?;
    let keys = Arc::clone(shared);
    let reader = sys::read_input(move |bytes| {
        let listener = keys.lock().unwrap_or_else(PoisonError::into_inner);
        if let Listener::Application(application) = &*listener {
            application.send(Message::Input(bytes.to_vec()));
        }
        true
    })?;
    // It reads only while a session has the terminal in raw mode.
    reader.pause();
    Ok(reader)
}

struct Session<'a> {
    host: &'a Arc<Host>,
    args: &'a [String],
    package_root: &'a str,
    kitty_keyboard: bool,
}

impl Session<'_> {
    fn run(
        &self,
        launch_args: LaunchArgs,
        shared: &Shared,
        reader: &Arc<InputReader>,
    ) -> (io::Result<Exit>, Option<WorkspaceHandoff>) {
        let host = self.host;
        let device = ProcessTerminal::reading(Arc::clone(reader));
        let options = self.render_options();
        let mut terminal = Terminal::process(device, options, Some(graphics(&host.env)));
        let wall = Arc::new(WallClock);
        let size = terminal.size();
        let mut app = App::new(Startup {
            host: Arc::clone(host),
            clock: wall.clone(),
            launch_args,
            launch_context: self.launch_context(),
            registry: ProviderRegistry::new((**host).clone(), Arc::new(SystemHttp), wall.clone()),
            provider_override: None,
            viewport: create_terminal_viewport(
                size.map(|size| size.columns),
                size.map(|size| size.rows),
                None,
                false,
            ),
            output: Output {
                is_tty: true,
                color_bits: Some(u32::from(stream_color_bits(
                    &Vars(&host.env),
                    host.platform == Platform::Win32,
                ))),
            },
            version: APP_VERSION.to_string(),
        });
        bench_trace::startup_mark("settings-loaded", None);
        let title = interactive::startup_title(host, &app.state.settings);
        if let Err(error) = terminal.write(&build_terminal_title_sequence(&title)) {
            return (Err(error), None);
        }
        let clock = LoopClock::System(SystemClock);
        let mut cx = Cx::new(Arc::clone(host), wall, terminal, clock);
        listen(shared, Listener::Application(cx.poster()));
        bench_trace::startup_mark("render-start", None);
        let exit = run(&mut app, &mut cx);
        (exit, app.handoff.take())
    }

    fn render_options(&self) -> RenderOptions {
        let windows = self.host.platform == Platform::Win32;
        let colors = ColorProfile::detect(&Vars(&self.host.env), self.args, true, windows);
        RenderOptions {
            depth: colors.ink,
            history_depth: colors.measured,
            kitty_keyboard: self.kitty_keyboard,
            ..RenderOptions::default()
        }
    }

    fn launch_context(&self) -> ResolveLaunchContextOptions {
        ResolveLaunchContextOptions {
            package_root: self.package_root.to_string(),
            exec_path: own_path(),
            forward_args: self.args.to_vec(),
            ..ResolveLaunchContextOptions::default()
        }
    }
}

/// The channel for the logo's images. The terminal is asked what it supports when the logo
/// first wants to be one.
fn graphics(env: &Env) -> SharedGraphics {
    Rc::new(RefCell::new(StartupGraphicsChannel::new(
        StartupGraphicsOptions {
            tmux: env.is_truthy("TMUX"),
            disabled: env.is_truthy("STY")
                || env.get("TERM") == Some("dumb")
                || env.get("INK_SCREEN_READER") == Some("true"),
        },
    )))
}

/// The path of this program.
pub fn own_path() -> String {
    std::env::current_exe()
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_else(|_| "ubume".to_string())
}

/// The launcher of the npm package, which shows where Ubume is installed.
const INSTALLED_LAUNCHER: [&str; 2] = ["bin", "ubume.js"];

/// The folder Ubume is installed in: the nearest one above the program that has the npm
/// package's launcher. A development build, whose program is in a build folder elsewhere, uses
/// the source folder it was built from.
pub fn package_root(executable: &str) -> String {
    let path = Path::new(executable);
    let real = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let launcher: PathBuf = INSTALLED_LAUNCHER.iter().collect();
    let source = || {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(2)?;
        cfg!(debug_assertions).then_some(root)
    };
    real.ancestors()
        .skip(1)
        .find(|folder| folder.join(&launcher).is_file())
        .or_else(source)
        .or_else(|| real.parent().and_then(Path::parent))
        .unwrap_or(Path::new("."))
        .to_string_lossy()
        .into_owned()
}

#[cfg(test)]
mod tests {
    use ubume_term::ColorDepth;

    use super::*;

    #[test]
    fn the_installation_is_the_folder_with_the_launcher() {
        let folder = tempfile::tempdir().expect("a folder");
        let root = folder.path().canonicalize().expect("it resolves");
        let program = root.join("vendor").join("bin").join("ubume");
        for file in [
            &program,
            &root.join(INSTALLED_LAUNCHER.iter().collect::<PathBuf>()),
        ] {
            std::fs::create_dir_all(file.parent().expect("a parent")).expect("a folder");
            std::fs::write(file, "").expect("a file");
        }
        let found = package_root(&program.display().to_string());
        assert_eq!(found, root.display().to_string());
    }

    #[test]
    fn a_windows_terminal_gets_its_colors() {
        let depths = |platform: Platform| {
            let host = Arc::new(Host::new(platform, Env::new(platform), "", ""));
            let session = Session {
                host: &host,
                args: &[],
                package_root: "",
                kitty_keyboard: false,
            };
            let options = session.render_options();
            (options.depth, options.history_depth)
        };
        let (every, none) = (ColorDepth::TrueColor, ColorDepth::None);
        assert_eq!(depths(Platform::Win32), (every, every));
        assert_eq!(
            depths(Platform::Linux),
            (none, none),
            "a terminal that says nothing about itself"
        );
    }

    #[test]
    fn a_development_build_uses_its_source_folder() {
        let root = package_root(&own_path());
        assert!(Path::new(&root).join("Cargo.lock").is_file(), "{root}");
    }
}

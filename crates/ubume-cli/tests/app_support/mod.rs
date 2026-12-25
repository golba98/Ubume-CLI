//! An application on a throwaway home, for tests of its parts.
#![allow(dead_code, reason = "each test file uses some of these")]

use std::cell::RefCell;
use std::fs;
use std::io;
use std::path::Path;
use std::sync::{Arc, Mutex};
use ubume_cli::app::App;
use ubume_cli::app::state::app_state::{Output, Startup};
use ubume_cli::runtime::driver;
use ubume_cli::runtime::event_loop::{Cx, Exit, LoopClock, run};
use ubume_cli::runtime::terminal::{Device, Terminal};
use ubume_core::clock::{Clock, ManualClock};
use ubume_core::config::launch_args::parse_launch_args;
use ubume_core::http::SystemHttp;
use ubume_core::provider_launcher::types::ProviderWorkspaceConfig;
use ubume_core::provider_launcher::workspace_config::get_provider_workspace_config_file;
use ubume_core::provider_launcher::workspace_config::load_provider_workspace_config;
use ubume_core::provider_runtime::registry::ProviderRegistry;
use ubume_core::providers::types::BackendProvider;
use ubume_core::version::update_check::get_update_check_cache_file_path;
use ubume_core::workspace::launch_context::ResolveLaunchContextOptions;
use ubume_core::workspace::workspace_root::resolve_workspace_root;
use ubume_core::{Env, Host, Platform};
use ubume_term::RenderOptions;
use ubume_term::sys::Size;
use ubume_testkit::{Grid, IsolatedEnv};
use ubume_ui::layout::create_terminal_viewport;

thread_local! {
    /// The clock of this test's application, which its loop has to move.
    static TIME: RefCell<Option<ManualClock>> = const { RefCell::new(None) };
}

/// The application started in `host` with these arguments.
pub fn app(host: &Host, args: &[&str]) -> App {
    app_at(host, args, &start_time())
}

/// The time of day tests start at.
pub fn start_time() -> ManualClock {
    ManualClock::new(1_765_000_000_000.0)
}

/// [`app`] on a clock the test keeps, for [`run_app_at`].
pub fn app_at(host: &Host, args: &[&str], time: &ManualClock) -> App {
    start(host, args, time, None)
}

/// [`app`] with `provider` running every prompt.
pub fn app_with_provider(host: &Host, provider: Option<Arc<dyn BackendProvider>>) -> App {
    start(host, &[], &start_time(), provider)
}

fn start(
    host: &Host,
    args: &[&str],
    time: &ManualClock,
    provider: Option<Arc<dyn BackendProvider>>,
) -> App {
    TIME.with(|kept| *kept.borrow_mut() = Some(time.clone()));
    let args: Vec<String> = args.iter().map(|arg| (*arg).to_string()).collect();
    let clock: Arc<dyn Clock> = Arc::new(time.clone());
    App::new(Startup {
        host: Arc::new(host.clone()),
        clock: Arc::clone(&clock),
        launch_args: parse_launch_args(&args).expect("valid arguments"),
        launch_context: ResolveLaunchContextOptions::default(),
        registry: ProviderRegistry::new(host.clone(), Arc::new(SystemHttp), clock),
        provider_override: provider,
        viewport: create_terminal_viewport(Some(100), Some(30), None, false),
        output: Output {
            is_tty: true,
            color_bits: None,
        },
        version: "0.1.18".to_string(),
    })
}

/// Writes a file and the folders it is in.
pub fn write(path: &str, text: &str) {
    let path = Path::new(path);
    fs::create_dir_all(path.parent().expect("a folder")).expect("created");
    fs::write(path, text).expect("written");
}

/// A host whose every folder is in the sandbox.
pub fn host(sandbox: &IsolatedEnv) -> Host {
    let root = sandbox.root().display().to_string();
    let home = format!("{root}/home");
    let folders = [
        ("PATH", String::new()),
        ("HOME", home.clone()),
        ("USERPROFILE", home.clone()),
        ("UBUME_DATA_DIR", format!("{root}/data")),
        ("CODEX_HOME", format!("{root}/codex")),
        ("CLAUDE_CONFIG_DIR", format!("{root}/claude")),
        ("VIBE_HOME", format!("{root}/vibe")),
        // No update checks: they would ask the real registry, and go on for as long as the
        // application runs.
        ("UBUME_CHANNEL", "local-dev".to_string()),
    ];
    Host::new(
        Platform::current(),
        Env::from_pairs(Platform::current(), folders),
        &home,
        &format!("{root}/project"),
    )
}

/// A home with a saved route, a custom theme and an update found by version 0.1.18.
pub fn prepared() -> (IsolatedEnv, Host) {
    let sandbox = IsolatedEnv::new();
    let host = host(&sandbox);
    write(
        &format!("{}/.ubume-settings.json", host.home),
        r##"{"ui":{"theme":"custom","customTheme":{"accent":"#112233"}}}"##,
    );
    let workspace = resolve_workspace_root(&host);
    write(
        &get_provider_workspace_config_file(&host, &workspace, false),
        r#"{"activeRoute":{"providerId":"anthropic","modelId":"opus","backendKind":"claude-code-auth","reasoning":"high"}}"#,
    );
    write(
        &get_update_check_cache_file_path(&host),
        r#"{"lastChecked":5,"currentVersion":"0.1.18","latestVersion":"0.2.0","updateAvailable":true}"#,
    );
    (sandbox, host)
}

/// The provider choices as saved on disk.
pub fn saved_config(host: &Host) -> ProviderWorkspaceConfig {
    load_provider_workspace_config(host, &resolve_workspace_root(host), false)
}

struct NoDevice;

impl Device for NoDevice {
    fn size(&self) -> Option<Size> {
        Some(SIZE)
    }
    fn take_keyboard(&mut self) -> io::Result<()> {
        Ok(())
    }
    fn release_keyboard(&mut self) {}
}

/// Runs `first` as a handler of the application, and then the loop until nothing is left to
/// do: timers fire in order without waiting and work on other threads is waited for.
pub fn run_app(app: &mut App, first: impl FnOnce(&mut App, &mut Cx<App>) + 'static) -> Exit {
    run_app_shown(app, first).0
}

/// [`run_app`], with the screen as the application left it.
pub fn run_app_shown(
    app: &mut App,
    first: impl FnOnce(&mut App, &mut Cx<App>) + 'static,
) -> (Exit, Grid) {
    let (exit, text) = run_app_written(app, first);
    (exit, Grid::from_ansi(&text, SIZE.columns, SIZE.rows))
}

/// [`run_app`], with everything the application wrote to the terminal.
pub fn run_app_written(
    app: &mut App,
    first: impl FnOnce(&mut App, &mut Cx<App>) + 'static,
) -> (Exit, String) {
    let host = Arc::clone(&app.services.host);
    let wall = Arc::clone(&app.services.clock);
    let written = Written::default();
    let out = Box::new(written.clone());
    let terminal = Terminal::new(Box::new(NoDevice), out, RenderOptions::default(), None);
    let time = TIME
        .with(|kept| kept.borrow().clone())
        .expect("app() was called");
    let clock = LoopClock::Manual(driver::ManualClock::following(&time));
    let mut cx = Cx::new(host, wall, terminal, clock);
    cx.next_turn(first);
    let exit = run(app, &mut cx).expect("the loop runs");
    let bytes = written.0.lock().expect("written").clone();
    (exit, String::from_utf8(bytes).expect("text"))
}

/// The terminal of these tests.
const SIZE: Size = Size {
    columns: 100,
    rows: 30,
};

/// What the application wrote to the terminal.
#[derive(Clone, Default)]
struct Written(Arc<Mutex<Vec<u8>>>);

impl io::Write for Written {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().expect("written").extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

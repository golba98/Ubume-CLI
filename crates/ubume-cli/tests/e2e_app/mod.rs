//! Whole-application scenarios: the real `App` on a thread of its own, keys typed as bytes
//! the way a terminal delivers them, the screen read back through a terminal emulator, and a
//! provider the test controls step by step. Each scenario that the reference runs as a
//! process of its own runs here as a process of its own: the parent test starts this test
//! binary again for one scenario and reads how it ended.
#![allow(dead_code, reason = "each test file uses some of these")]

use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use ubume_cli::app::App;
use ubume_cli::app::state::app_state::{Output, Startup};
use ubume_cli::runtime::driver::SystemClock as LoopSystemClock;
use ubume_cli::runtime::event_loop::{Cx, Exit, LoopClock, Message, Poster, run};
use ubume_cli::runtime::terminal::{Device, Terminal};
use ubume_core::cancel::CancelToken;
use ubume_core::clock::{Clock, SystemClock};
use ubume_core::config::launch_args::parse_launch_args;
use ubume_core::http::SystemHttp;
use ubume_core::latch::Latch;
use ubume_core::provider_runtime::registry::ProviderRegistry;
use ubume_core::providers::types::{
    BackendAuthState, BackendProvider, BackendRunOptions, ProviderEvent, ProviderRunControl,
    SharedRunHandlers,
};
use ubume_core::workspace::launch_context::ResolveLaunchContextOptions;
use ubume_core::{Env, Host, Platform};
use ubume_term::RenderOptions;
use ubume_term::sys::{Signal, Size};
use ubume_testkit::{IsolatedEnv, Screen};
use ubume_ui::layout::create_terminal_viewport;

/// How long a condition may take on a busy machine: a minute, or `UBUME_E2E_LIMIT_SECS` (a
/// run that expects a failure does not need to wait that long to see it).
pub fn limit() -> Duration {
    let seconds = std::env::var("UBUME_E2E_LIMIT_SECS")
        .ok()
        .and_then(|text| text.parse().ok())
        .unwrap_or(60);
    Duration::from_secs(seconds)
}

// ---------------------------------------------------------------------------------------
// Processes
// ---------------------------------------------------------------------------------------

/// A throwaway home with a project folder, and the scenarios run on it one after another.
pub struct Run {
    pub env: IsolatedEnv,
}

impl Run {
    pub fn new() -> Run {
        let env = IsolatedEnv::new();
        // The reference's project folder has a name of its own; this one keeps the sandbox's.
        Run { env }
    }

    pub fn project(&self) -> PathBuf {
        self.env.project()
    }

    /// Runs one scenario of the calling test binary as a process of its own, and fails with
    /// what it printed when it does not end well.
    pub fn child(&self, scenario: &str, extra: &[(&str, &str)]) {
        let exe = std::env::current_exe().expect("this test binary");
        let mut command = Command::new(exe);
        command
            .args([
                "scenario_child",
                "--exact",
                "--nocapture",
                "--test-threads=1",
            ])
            .env_clear()
            .envs(self.env.vars())
            .env("UBUME_E2E_SCENARIO", scenario)
            .envs(
                std::env::var("UBUME_E2E_LIMIT_SECS")
                    .map(|seconds| ("UBUME_E2E_LIMIT_SECS", seconds)),
            )
            .envs(extra.iter().copied())
            .current_dir(self.project())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let child = command.spawn().expect("the scenario starts");
        let id = child.id();
        let (done, result) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = done.send(child.wait_with_output());
        });
        match result.recv_timeout(Duration::from_secs(240)) {
            Ok(Ok(output)) => assert!(
                output.status.success(),
                "{scenario}: {}\n--- stdout\n{}\n--- stderr\n{}",
                output.status,
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            ),
            Ok(Err(error)) => panic!("{scenario}: {error}"),
            Err(_) => {
                let _ = Command::new("/bin/kill")
                    .args(["-9", &id.to_string()])
                    .status();
                panic!("{scenario}: timed out");
            }
        }
    }

    /// Runs `scenarios` in order, each as a process of its own.
    pub fn scenarios(&self, scenarios: &[&str]) {
        for scenario in scenarios {
            self.child(scenario, &[]);
        }
    }
}

/// In the scenario's own process: the name it was started for and its host.
pub fn child_scenario() -> Option<(String, Host)> {
    let name = std::env::var("UBUME_E2E_SCENARIO").ok()?;
    Some((name, host_from_process()))
}

/// The host the parent prepared: every folder in the sandbox.
fn host_from_process() -> Host {
    let root = std::env::var("UBUME_DEV_SANDBOX").expect("a sandbox");
    let pairs: Vec<(String, String)> = std::env::vars()
        .filter(|(name, _)| !name.starts_with("UBUME_E2E"))
        .chain([("UBUME_CHANNEL".to_string(), "local-dev".to_string())])
        .collect();
    let home = std::env::var("HOME").expect("a home");
    Host::new(
        Platform::current(),
        Env::from_pairs(
            Platform::current(),
            pairs
                .iter()
                .map(|(name, value)| (name.as_str(), value.as_str())),
        ),
        &home,
        &format!("{root}/project"),
    )
}

/// `host` with these variables set.
pub fn with_env(host: &Host, extra: &[(&str, &str)]) -> Host {
    let mut pairs: Vec<(String, String)> = host
        .env
        .iter()
        .filter(|(name, _)| !extra.iter().any(|(extra, _)| extra == name))
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .collect();
    pairs.extend(
        extra
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string())),
    );
    Host::new(
        host.platform,
        Env::from_pairs(
            host.platform,
            pairs
                .iter()
                .map(|(name, value)| (name.as_str(), value.as_str())),
        ),
        &host.home,
        &host.cwd,
    )
}

/// Writes an executable script.
#[cfg(unix)]
pub fn script(path: &Path, text: &str) {
    std::fs::write(path, text).expect("the script is written");
    ubume_testkit::make_executable(path);
}

// ---------------------------------------------------------------------------------------
// The application
// ---------------------------------------------------------------------------------------

struct SharedDevice(Arc<Mutex<Size>>);

impl Device for SharedDevice {
    fn size(&self) -> Option<Size> {
        // A terminal that reports no size at all is the reference's `columns = 0`.
        let size = *self.0.lock().expect("size");
        (size.columns > 0 && size.rows > 0).then_some(size)
    }
    fn take_keyboard(&mut self) -> io::Result<()> {
        Ok(())
    }
    fn release_keyboard(&mut self) {}
}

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

/// What starts the application: the arguments, a provider to run every prompt, and a way to
/// change the registry before the application owns it.
/// What changes the registry before the application owns it.
pub type RegistrySetup = Box<dyn FnOnce(&ProviderRegistry) + Send>;

pub struct Launch {
    pub args: Vec<String>,
    pub provider: Option<Arc<dyn BackendProvider>>,
    pub registry: Option<RegistrySetup>,
    pub columns: u16,
    pub rows: u16,
}

impl Launch {
    pub fn new() -> Launch {
        Launch {
            args: Vec::new(),
            provider: None,
            registry: None,
            columns: 100,
            rows: 30,
        }
    }
    pub fn args(mut self, args: &[&str]) -> Launch {
        self.args = args.iter().map(|arg| (*arg).to_string()).collect();
        self
    }
    pub fn provider(mut self, provider: Arc<dyn BackendProvider>) -> Launch {
        self.provider = Some(provider);
        self
    }
    pub fn registry(mut self, set: impl FnOnce(&ProviderRegistry) + Send + 'static) -> Launch {
        self.registry = Some(Box::new(set));
        self
    }
    pub fn size(mut self, columns: u16, rows: u16) -> Launch {
        self.columns = columns;
        self.rows = rows;
        self
    }
}

/// The application running, and what a user has of it: a keyboard and a screen.
pub struct Ui {
    poster: Poster<App>,
    written: Written,
    screen: Mutex<(Screen, usize)>,
    size: Arc<Mutex<Size>>,
    join: Mutex<Option<JoinHandle<Result<Exit, String>>>>,
    exited: Arc<AtomicBool>,
}

impl Ui {
    pub fn start(host: &Host, launch: Launch) -> Ui {
        let written = Written::default();
        let size = Arc::new(Mutex::new(Size {
            columns: launch.columns,
            rows: launch.rows,
        }));
        let exited = Arc::new(AtomicBool::new(false));
        let (ready, poster) = mpsc::channel();
        let host = host.clone();
        let out = written.clone();
        let device = Arc::clone(&size);
        let done = Arc::clone(&exited);
        let join = std::thread::Builder::new()
            .name("e2e-app".to_string())
            .spawn(move || {
                let clock: Arc<dyn Clock> = Arc::new(SystemClock);
                let registry =
                    ProviderRegistry::new(host.clone(), Arc::new(SystemHttp), Arc::clone(&clock));
                if let Some(set) = launch.registry {
                    set(&registry);
                }
                let mut app = App::new(Startup {
                    host: Arc::new(host.clone()),
                    clock: Arc::clone(&clock),
                    launch_args: parse_launch_args(&launch.args).expect("valid arguments"),
                    launch_context: ResolveLaunchContextOptions::default(),
                    registry,
                    provider_override: launch.provider,
                    viewport: create_terminal_viewport(
                        Some(launch.columns),
                        Some(launch.rows),
                        None,
                        false,
                    ),
                    output: Output {
                        is_tty: true,
                        color_bits: None,
                    },
                    version: "0.1.18".to_string(),
                });
                let terminal = Terminal::new(
                    Box::new(SharedDevice(device)),
                    Box::new(out),
                    RenderOptions::default(),
                    None,
                );
                let mut cx = Cx::new(
                    Arc::new(host),
                    clock,
                    terminal,
                    LoopClock::System(LoopSystemClock),
                );
                let _ = ready.send(cx.poster());
                let result = run(&mut app, &mut cx).map_err(|error| error.to_string());
                done.store(true, Ordering::SeqCst);
                result
            })
            .expect("the application thread starts");
        let poster = poster
            .recv_timeout(limit())
            .expect("the application starts");
        Ui {
            poster,
            written,
            screen: Mutex::new((Screen::new(size_columns(&size), size_rows(&size)), 0)),
            size,
            join: Mutex::new(Some(join)),
            exited,
        }
    }

    /// Types `text`: one read of the terminal.
    pub fn keys(&self, text: &str) {
        self.poster.send(Message::Input(text.as_bytes().to_vec()));
    }

    /// Runs `look` on the application's thread and gives back what it found.
    pub fn ask<T: Send + 'static>(&self, look: impl FnOnce(&mut App) -> T + Send + 'static) -> T {
        let (reply, answer) = mpsc::channel();
        self.poster.post(move |app, _| {
            let _ = reply.send(look(app));
        });
        answer
            .recv_timeout(limit())
            .expect("the application answers")
    }

    fn fed(&self) -> std::sync::MutexGuard<'_, (Screen, usize)> {
        let mut guard = self.screen.lock().expect("screen");
        let bytes = self.written.0.lock().expect("written");
        let seen = guard.1;
        guard.0.feed(&bytes[seen..]);
        guard.1 = bytes.len();
        drop(bytes);
        guard
    }

    /// A lone Escape: the keys that follow are only told apart from the start of a key
    /// sequence once the input stage has waited, so this waits too, as the reference's
    /// tests pause after it.
    pub fn escape(&self) {
        self.keys("\u{1b}");
        std::thread::sleep(Duration::from_millis(300));
    }

    /// Every byte the application wrote to the terminal so far.
    pub fn raw(&self) -> Vec<u8> {
        self.written.0.lock().expect("written").clone()
    }

    /// The rows of the last frame the application drew, as it drew them (not as an emulator
    /// of some size shows them).
    pub fn last_frame(&self) -> Vec<String> {
        last_frame_of(&self.raw())
    }

    /// The rows on the screen now.
    pub fn frame(&self) -> String {
        self.fed().0.viewport().join("\n")
    }

    /// Everything on screen and in scrollback.
    pub fn output(&self) -> String {
        self.fed().0.transcript().join("\n")
    }

    /// The screen, for a failure message.
    pub fn describe(&self) -> String {
        self.fed().0.describe()
    }

    /// Changes the size the terminal reports and tells the application, leaving the
    /// emulator alone: for a burst of sizes whose output is read at the size it ends on.
    pub fn resize_device(&self, columns: u16, rows: u16) {
        *self.size.lock().expect("size") = Size { columns, rows };
        self.poster.send(Message::Signal(Signal::Resize));
    }

    /// Looks at the emulator.
    pub fn inspect<T>(&self, look: impl FnOnce(&mut Screen) -> T) -> T {
        look(&mut self.fed().0)
    }

    /// Waits until the frame has not changed for `quiet`.
    pub fn settle(&self, quiet: Duration) {
        let mut last = self.frame();
        let mut since = Instant::now();
        let start = Instant::now();
        while since.elapsed() < quiet {
            assert!(
                start.elapsed() < limit(),
                "the screen never settled\n{}",
                self.describe()
            );
            std::thread::sleep(Duration::from_millis(10));
            let now = self.frame();
            if now != last {
                last = now;
                since = Instant::now();
            }
        }
    }

    pub fn exited(&self) -> bool {
        self.exited.load(Ordering::SeqCst)
    }

    /// Waits until `ready` holds, looking again every few milliseconds.
    pub fn until(&self, label: &str, ready: impl Fn(&Ui) -> bool) {
        self.until_within(label, limit(), ready);
    }

    pub fn until_within(&self, label: &str, limit: Duration, ready: impl Fn(&Ui) -> bool) {
        let start = Instant::now();
        while !ready(self) {
            assert!(
                start.elapsed() < limit,
                "gave up waiting for {label}\n{}",
                self.describe()
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Waits until the frame holds `text`.
    pub fn until_frame(&self, text: &str) {
        self.until(&format!("{text:?} in the frame"), |ui| {
            ui.frame().contains(text)
        });
    }

    /// Waits until the output holds `text`.
    pub fn until_output(&self, text: &str) {
        self.until(&format!("{text:?} in the output"), |ui| {
            ui.output().contains(text)
        });
    }

    /// Ends the application as the terminal being closed does, and gives back how it ended.
    pub fn dispose(&self) -> Option<Exit> {
        let join = self.join.lock().expect("join").take()?;
        self.poster.post(|_, cx| cx.exit(0));
        match join.join() {
            Ok(result) => result.ok(),
            Err(panic) => std::panic::resume_unwind(panic),
        }
    }
}

impl Drop for Ui {
    fn drop(&mut self) {
        if let Some(join) = self.join.lock().expect("join").take() {
            self.poster.post(|_, cx| cx.exit(0));
            let _ = join.join();
        }
    }
}

fn size_columns(size: &Arc<Mutex<Size>>) -> u16 {
    size.lock().expect("size").columns
}

fn size_rows(size: &Arc<Mutex<Size>>) -> u16 {
    size.lock().expect("size").rows
}

// ---------------------------------------------------------------------------------------
// The provider
// ---------------------------------------------------------------------------------------

/// One run a controlled provider was asked for.
pub struct RunCall {
    pub prompt: String,
    pub handlers: SharedRunHandlers,
    pub stopped: Latch,
    pub history: Vec<String>,
    pub mode: String,
    pub plan_mode: bool,
}

impl RunCall {
    pub fn delta(&self, text: &str) {
        self.handlers
            .event(ProviderEvent::AssistantDelta(text.to_string()));
    }
    pub fn stop(&self) {
        self.stopped.set();
    }
    pub fn respond(&self, text: &str) {
        self.handlers
            .event(ProviderEvent::Response(text.to_string()));
    }
}

/// A provider whose runs the test answers when it chooses. Cancelling a run takes 50 ms to
/// clean up, and a run started meanwhile is recorded as an overlap.
pub struct Controlled {
    pub runs: Mutex<Vec<Arc<RunCall>>>,
    pub cancels: Arc<AtomicU32>,
    pub overlapped: AtomicBool,
    cleanup_pending: Arc<AtomicBool>,
}

impl Controlled {
    pub fn new() -> Arc<Controlled> {
        Arc::new(Controlled {
            runs: Mutex::default(),
            cancels: Arc::new(AtomicU32::new(0)),
            overlapped: AtomicBool::new(false),
            cleanup_pending: Arc::new(AtomicBool::new(false)),
        })
    }

    pub fn count(&self) -> usize {
        self.runs.lock().expect("runs").len()
    }

    pub fn run(&self, index: usize) -> Arc<RunCall> {
        Arc::clone(&self.runs.lock().expect("runs")[index])
    }
}

impl BackendProvider for Controlled {
    fn id(&self) -> &'static str {
        "codex-subprocess"
    }
    fn label(&self) -> String {
        "Test".to_string()
    }
    fn description(&self) -> String {
        "test".to_string()
    }
    fn auth_state(&self) -> BackendAuthState {
        BackendAuthState::Delegated
    }
    fn auth_label(&self) -> String {
        "test".to_string()
    }
    fn status_message(&self) -> String {
        "test".to_string()
    }
    fn supports_models(&self, _model: &str) -> bool {
        true
    }
    fn run(
        &self,
        prompt: &str,
        options: BackendRunOptions,
        handlers: SharedRunHandlers,
    ) -> Option<CancelToken> {
        if self.cleanup_pending.load(Ordering::SeqCst) {
            self.overlapped.store(true, Ordering::SeqCst);
        }
        let stopped = Latch::new();
        handlers.event(ProviderEvent::RunControl(ProviderRunControl {
            stopped: stopped.clone(),
            steer: None,
        }));
        self.runs.lock().expect("runs").push(Arc::new(RunCall {
            prompt: prompt.to_string(),
            handlers,
            stopped: stopped.clone(),
            history: options
                .conversation_history
                .unwrap_or_default()
                .into_iter()
                .map(|message| message.content)
                .collect(),
            mode: options.runtime.mode.id().to_string(),
            plan_mode: options.runtime.plan_mode,
        }));
        let token = CancelToken::new();
        let cleanup = Arc::clone(&self.cleanup_pending);
        let cancels = Arc::clone(&self.cancels);
        token.on_cancel(move || {
            if stopped.is_set() {
                return;
            }
            cancels.fetch_add(1, Ordering::SeqCst);
            cleanup.store(true, Ordering::SeqCst);
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(50));
                cleanup.store(false, Ordering::SeqCst);
                stopped.set();
            });
        });
        Some(token)
    }
}

/// A host whose folders are all in `env`'s sandbox and whose project folder is `project` in
/// it (made), with these variables set on top.
pub fn host_in(env: &IsolatedEnv, project: &str, extra: &[(&str, &str)]) -> Host {
    let folder = env.root().join(project);
    std::fs::create_dir_all(&folder).expect("the project folder");
    let cwd = folder.display().to_string();
    let mut pairs: Vec<(String, String)> = env
        .vars()
        .into_iter()
        .filter(|(name, _)| !extra.iter().any(|(extra, _)| extra == name))
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .collect();
    pairs.push(("UBUME_CHANNEL".to_string(), "local-dev".to_string()));
    pairs.extend(
        extra
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string())),
    );
    Host::new(
        Platform::current(),
        Env::from_pairs(
            Platform::current(),
            pairs
                .iter()
                .map(|(name, value)| (name.as_str(), value.as_str())),
        ),
        &env.home().display().to_string(),
        &cwd,
    )
}

// ---------------------------------------------------------------------------------------
// A provider runtime with some operations replaced
// ---------------------------------------------------------------------------------------

use ubume_core::provider_runtime::types::{
    ProviderBackendKind, ProviderChatRequest, ProviderId, ProviderModelDiscoveryResult,
    ProviderRouteValidationRequest, ProviderRouteValidationResult, ProviderRuntime,
    RefreshModelsOptions,
};

pub type RunFn =
    Arc<dyn Fn(ProviderChatRequest, SharedRunHandlers) -> Option<CancelToken> + Send + Sync>;
pub type DiscoverFn = Arc<dyn Fn() -> ProviderModelDiscoveryResult + Send + Sync>;
pub type RefreshFn = Arc<
    dyn Fn(
            &RefreshModelsOptions,
            &CancelToken,
        ) -> Option<Result<ProviderModelDiscoveryResult, String>>
        + Send
        + Sync,
>;

/// The runtime of a provider with the operations a test gives replaced, as the reference's
/// fixtures assign over the native runtime's methods.
pub struct Wrapped {
    pub inner: Arc<dyn ProviderRuntime>,
    pub configured: Option<bool>,
    pub discover: Option<DiscoverFn>,
    pub refresh: Option<RefreshFn>,
    pub run: Option<RunFn>,
}

impl Wrapped {
    /// Puts a wrapper of the registry's runtime for `provider` in its place.
    pub fn install(
        registry: &ProviderRegistry,
        provider: ProviderId,
        build: impl FnOnce(Wrapped) -> Wrapped,
    ) {
        let inner = registry.get_provider_runtime(provider);
        let wrapped = build(Wrapped {
            inner,
            configured: None,
            discover: None,
            refresh: None,
            run: None,
        });
        registry.replace_runtime(Arc::new(wrapped));
    }
}

impl ProviderRuntime for Wrapped {
    fn provider_id(&self) -> ProviderId {
        self.inner.provider_id()
    }
    fn label(&self) -> String {
        self.inner.label()
    }
    fn model_picker_label(&self) -> Option<String> {
        self.inner.model_picker_label()
    }
    fn backend_kind(&self) -> ProviderBackendKind {
        self.inner.backend_kind()
    }
    fn route_available(&self) -> bool {
        self.inner.route_available()
    }
    fn route_status(&self) -> String {
        self.inner.route_status()
    }
    fn route_setup_message(&self) -> Option<String> {
        self.inner.route_setup_message()
    }
    fn launch_available(&self) -> bool {
        self.inner.launch_available()
    }
    fn is_route_configured(&self) -> Option<bool> {
        self.configured.or_else(|| self.inner.is_route_configured())
    }
    fn validate_route(
        &self,
        request: &ProviderRouteValidationRequest,
        cancel: &CancelToken,
    ) -> Option<Result<ProviderRouteValidationResult, String>> {
        self.inner.validate_route(request, cancel)
    }
    fn discover_models(&self) -> ProviderModelDiscoveryResult {
        match &self.discover {
            Some(discover) => discover(),
            None => self.inner.discover_models(),
        }
    }
    fn refresh_models(
        &self,
        options: &RefreshModelsOptions,
        cancel: &CancelToken,
    ) -> Option<Result<ProviderModelDiscoveryResult, String>> {
        match &self.refresh {
            Some(refresh) => refresh(options, cancel),
            None => self.inner.refresh_models(options, cancel),
        }
    }
    fn run(
        &self,
        request: ProviderChatRequest,
        handlers: SharedRunHandlers,
    ) -> Option<CancelToken> {
        match &self.run {
            Some(run) => run(request, handlers),
            None => self.inner.run(request, handlers),
        }
    }
}

/// The rows of the last frame in `raw`, without styling: what the reference reads from Ink as
/// its last output. A frame sits between the terminal's begin and end of
/// a synchronized update and starts by moving up over the one before it.
pub fn last_frame_of(raw: &[u8]) -> Vec<String> {
    let text = String::from_utf8_lossy(raw);
    let end = text.rfind("\u{1b}[?2026l").expect("a frame was drawn");
    let start = text[..end].rfind("\u{1b}[?2026h").expect("its start") + "\u{1b}[?2026h".len();
    let body = &text[start..end];
    // The move up over the last frame.
    let body = match body.strip_prefix("\u{1b}[") {
        Some(rest) => match rest.find('A') {
            Some(index) if rest[..index].bytes().all(|byte| byte.is_ascii_digit()) => {
                &rest[index + 1..]
            }
            _ => body,
        },
        None => body,
    };
    let plain = ubume_text::ansi::strip(body).into_owned();
    // One return to the first column; another one belongs to an empty first row.
    let plain = plain.strip_prefix('\r').unwrap_or(&plain);
    let mut rows: Vec<String> = plain.split("\r\n").map(str::to_string).collect();
    if rows.last().is_some_and(String::is_empty) {
        rows.pop();
    }
    rows
}

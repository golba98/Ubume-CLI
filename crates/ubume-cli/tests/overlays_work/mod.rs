//! Helpers of the tests of the work overlays (workbench, tool approval, import, usage, update):
//! a machine like the one the parity scripts describe, a run on a terminal of any size with a
//! provider of the test's own, and typing a command as a person does.
#![allow(dead_code, reason = "each test file uses some of these")]

use std::cell::RefCell;
use std::io;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ubume_cli::app::App;
use ubume_cli::app::input::use_app_input::handle_submit;
use ubume_cli::app::state::app_state::{Output, Startup};
use ubume_cli::runtime::driver;
use ubume_cli::runtime::event_loop::{Cx, LoopClock, run};
use ubume_cli::runtime::input::Delivery;
use ubume_cli::runtime::terminal::{Device, Terminal};
use ubume_core::clock::{Clock, ManualClock};
use ubume_core::config::launch_args::parse_launch_args;
use ubume_core::http::SystemHttp;
use ubume_core::provider_runtime::registry::ProviderRegistry;
use ubume_core::providers::types::BackendProvider;
use ubume_core::session::app_session::SessionAction;
use ubume_core::{Env, Host};
use ubume_term::RenderOptions;
use ubume_term::sys::Size;
use ubume_testkit::{Grid, IsolatedEnv};
use ubume_ui::layout::create_terminal_viewport;

use crate::app_overlays::{Step, call, press};

/// The machine the parity scripts' `isolate()` describes, in UTC, with nothing on the path and
/// no update check at start. `extra` adds variables.
pub fn work_host(sandbox: &IsolatedEnv, extra: &[(&str, &str)]) -> Host {
    let root = sandbox.root().display().to_string();
    let plain = crate::app_support::host(sandbox);
    let mut variables: Vec<(String, String)> = [
        "HOME",
        "USERPROFILE",
        "UBUME_DATA_DIR",
        "CODEX_HOME",
        "CLAUDE_CONFIG_DIR",
        "VIBE_HOME",
    ]
    .iter()
    .filter_map(|name| Some((name.to_string(), plain.env.get(name)?.to_string())))
    .collect();
    variables.push(("PATH".to_string(), format!("{root}/bin:/usr/bin:/bin")));
    variables.push((
        "CODEX_EXECUTABLE".to_string(),
        "/ubume-missing/codex".to_string(),
    ));
    variables.push((
        "CLAUDE_EXECUTABLE".to_string(),
        "/ubume-missing/claude".to_string(),
    ));
    variables.push(("UBUME_PLAN_DIR".to_string(), format!("{root}/plans")));
    variables.push(("UBUME_UPDATE_CHECK".to_string(), "0".to_string()));
    variables.push(("TZ".to_string(), "UTC".to_string()));
    for (name, value) in extra {
        variables.retain(|(have, _)| have != name);
        variables.push((name.to_string(), value.to_string()));
    }
    let project = format!("{root}/project");
    std::fs::create_dir_all(&project).expect("the project folder");
    std::fs::create_dir_all(format!("{root}/bin")).expect("the bin folder");
    Host::new(
        plain.platform,
        Env::from_pairs(plain.platform, variables),
        &plain.home,
        &project,
    )
}

struct Fixed(Size);

impl Device for Fixed {
    fn size(&self) -> Option<Size> {
        Some(self.0)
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

/// What a run left.
pub struct Ran {
    /// The pictures, in order.
    pub pictures: Vec<Grid>,
    /// The application, as the loop left it.
    pub app: App,
    /// How the loop ended.
    pub exit: ubume_cli::runtime::event_loop::Exit,
}

/// Runs `script` on a terminal of `columns` by `rows`, one step per `gap` of the test clock,
/// with `provider` taking every prompt. A step that takes a picture waits until the screen
/// has been drawn for what came before.
pub fn run_script_gap(
    host: &Host,
    columns: u16,
    rows: u16,
    provider: Option<Arc<dyn BackendProvider>>,
    gap: Duration,
    script: Vec<Step>,
) -> Ran {
    let time = ManualClock::new(1_765_000_000_000.0);
    let clock: Arc<dyn Clock> = Arc::new(time.clone());
    let mut app = App::new(Startup {
        host: Arc::new(host.clone()),
        clock: Arc::clone(&clock),
        launch_args: parse_launch_args::<&str>(&[]).expect("valid arguments"),
        launch_context: Default::default(),
        registry: ProviderRegistry::new(host.clone(), Arc::new(SystemHttp), clock),
        provider_override: provider,
        viewport: create_terminal_viewport(Some(columns), Some(rows), None, false),
        output: Output {
            is_tty: true,
            color_bits: None,
        },
        version: "0.1.18".to_string(),
    });
    let written = Written::default();
    let terminal = Terminal::new(
        Box::new(Fixed(Size { columns, rows })),
        Box::new(written.clone()),
        RenderOptions::default(),
        None,
    );
    let loop_clock = LoopClock::Manual(driver::ManualClock::following(&time));
    let mut cx = Cx::new(
        Arc::new(host.clone()),
        Arc::new(time.clone()),
        terminal,
        loop_clock,
    );
    let pictures = Rc::new(RefCell::new(Vec::new()));
    let taken = pictures.clone();
    cx.next_turn(move |_, cx| {
        for (index, step) in script.into_iter().enumerate() {
            let delay = gap * (index as u32 + 1);
            match step {
                Step::Do(action) => {
                    cx.set_timeout(delay, action);
                }
                Step::Snap => {
                    let written = written.clone();
                    let taken = taken.clone();
                    cx.set_timeout(delay, move |_, _| {
                        let bytes = written.0.lock().expect("written").clone();
                        let text = String::from_utf8_lossy(&bytes).to_string();
                        taken
                            .borrow_mut()
                            .push(Grid::from_ansi(&text, columns, rows));
                    });
                }
            }
        }
    });
    let exit = run(&mut app, &mut cx).expect("the loop runs");
    let pictures = pictures.borrow().clone();
    Ran {
        pictures,
        app,
        exit,
    }
}

/// [`run_script_gap`] with steps 100 ms apart and no provider of its own.
pub fn run_work(host: &Host, columns: u16, rows: u16, script: Vec<Step>) -> Ran {
    run_script_gap(
        host,
        columns,
        rows,
        None,
        Duration::from_millis(100),
        script,
    )
}

/// A step that types `text` into the composer and presses Enter.
pub fn typed(text: &'static str) -> Step {
    call(move |app, cx| {
        app.dispatch(SessionAction::SetInput {
            value: text.to_string(),
            cursor: None,
        });
        handle_submit(app, cx);
    })
}

/// A step that sends one typed character.
pub fn letter(input: &'static str) -> Step {
    press(input, |_| {})
}

/// Writes a file and the folders it is in.
pub fn write(path: &str, text: &str) {
    crate::app_support::write(path, text);
}

// ─── Running a plan ───────────────────────────────────────────────────────────────────────

mod plan;
pub mod providers;
pub mod world;
pub use plan::{Action, run_plan};

use std::time::Duration as Wait;

/// An action that runs `action` as a handler of the application.
pub fn act(action: impl FnOnce(&mut App, &mut Cx<App>) + 'static) -> Action {
    Action::Do(Box::new(action))
}

/// An action that lets `ms` of real time pass, with the loop's clock running along.
pub fn pace(ms: u64) -> Action {
    Action::Pace(Wait::from_millis(ms))
}

/// The actions of waiting until the screen shows `wanted`, and a moment more.
#[allow(dead_code, reason = "each test file uses some of these")]
pub fn see(wanted: &'static str) -> Vec<Action> {
    vec![Action::See(wanted), pace(50)]
}

/// The actions of waiting until `holds` is true of the application, and a moment more.
#[allow(dead_code, reason = "each test file uses some of these")]
pub fn until(what: &'static str, holds: impl Fn(&App) -> bool + 'static) -> Vec<Action> {
    vec![Action::Until(what, Box::new(holds)), pace(50)]
}

/// The actions of pressing the keys of `text` as one read of the terminal, and waiting a moment.
pub fn keys(text: &'static str) -> Vec<Action> {
    vec![act(move |app, cx| press_text(app, cx, text)), pace(150)]
}

/// The actions of typing `text` as a prompt or a command, and Enter after it.
pub fn say(text: &'static str) -> Vec<Action> {
    vec![
        act(move |app, _| {
            app.dispatch(SessionAction::SetInput {
                value: text.to_string(),
                cursor: None,
            });
        }),
        act(|app, cx| press_text(app, cx, "\r")),
        pace(80),
    ]
}

/// One read of the terminal that holds `text`, as the application takes it.
pub fn press_text(app: &mut App, cx: &mut Cx<App>, text: &str) {
    let batch = vec![
        Delivery::Chunk(text.to_string()),
        Delivery::Input {
            text: text.to_string(),
            key: ubume_term::input::parse_input(text),
        },
    ];
    ubume_cli::app::screen::input(app, cx, batch);
}

/// The screen each picture shows: every picture adds to what the ones before wrote.
pub fn screens(pictures: &[String], columns: u16, rows: u16) -> Vec<Grid> {
    let mut written = String::new();
    pictures
        .iter()
        .map(|picture| {
            written.push_str(picture);
            Grid::from_ansi(&written, columns, rows)
        })
        .collect()
}

/// A plan in the order it is written: pieces that are actions or lists of them.
#[allow(unused_macros, reason = "each test file uses some of these")]
macro_rules! plan {
    ($($piece:expr),* $(,)?) => {{
        let mut all: Vec<$crate::overlays_work::Action> = Vec::new();
        $( $crate::overlays_work::Pieces::add($piece, &mut all); )*
        all
    }};
}

/// Something that adds actions to a plan.
pub trait Pieces {
    /// Appends what this is to `all`.
    fn add(self, all: &mut Vec<Action>);
}

impl Pieces for Action {
    fn add(self, all: &mut Vec<Action>) {
        all.push(self);
    }
}

impl Pieces for Vec<Action> {
    fn add(self, all: &mut Vec<Action>) {
        all.extend(self);
    }
}

/// Saves the provider route of a scenario: `openai`, `anthropic`, or `default` for none. Both
/// routes have no level, because the reference does not show the one it would send.
pub fn route(host: &Host, which: &str) {
    use ubume_core::provider_launcher::workspace_config::get_provider_workspace_config_file;
    use ubume_core::workspace::workspace_root::resolve_workspace_root;
    let saved = match which {
        "openai" => {
            r#"{"activeRoute":{"providerId":"openai","modelId":"gpt-5.4","backendKind":"codex-cli-auth"}}"#
        }
        "anthropic" => {
            r#"{"activeRoute":{"providerId":"anthropic","modelId":"opus","backendKind":"claude-code-auth"}}"#
        }
        _ => return crate::app_overlays::use_the_references_level(host),
    };
    let workspace = resolve_workspace_root(host);
    write(
        &get_provider_workspace_config_file(host, &workspace, false),
        saved,
    );
}

/// Writes an executable script.
pub fn write_script(path: &str, text: &str) {
    write(path, text);
    ubume_testkit::make_executable(path);
}

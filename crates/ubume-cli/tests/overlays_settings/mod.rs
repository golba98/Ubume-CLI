//! Helpers of the settings overlay tests: the machine the parity scripts describe, scenarios
//! as the goldens record them, and a runner that steps time in small amounts.
#![allow(dead_code, reason = "each test file uses some of these")]

use std::cell::RefCell;
use std::io;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Deserialize;
use ubume_cli::app::App;
use ubume_cli::app::state::app_state::{Output, Startup};
use ubume_cli::runtime::driver;
use ubume_cli::runtime::event_loop::{Cx, LoopClock, Task, run};
use ubume_cli::runtime::input::Delivery;
use ubume_cli::runtime::screen::SharedGraphics;
use ubume_cli::runtime::terminal::{Device, Terminal};
use ubume_core::Host;
use ubume_core::clock::{Clock, ManualClock};
use ubume_core::config::launch_args::parse_launch_args;
use ubume_core::http::SystemHttp;
use ubume_core::provider_launcher::workspace_config::get_provider_workspace_config_file;
use ubume_core::provider_runtime::registry::ProviderRegistry;
use ubume_core::workspace::workspace_root::resolve_workspace_root;
use ubume_term::RenderOptions;
use ubume_term::input::{Key, KeyInput};
use ubume_term::sys::Size;
use ubume_testkit::{Grid, IsolatedEnv};
use ubume_ui::layout::create_terminal_viewport;

use crate::app_overlays::{Step, call};
use crate::app_support;

/// One scenario of a parity script: what was typed and which files and variables there were.
#[derive(Deserialize)]
pub struct Scenario {
    pub name: String,
    pub columns: u16,
    pub rows: u16,
    pub open: String,
    pub keys: Vec<String>,
    pub providers: Option<ubume_json::Value>,
    pub env: std::collections::BTreeMap<String, String>,
    pub ansi: String,
}

/// The machine the parity scripts describe: the workspace is `~/work` in an isolated home, the
/// settings file has a custom theme, the saved provider choices are `providers` (`{}` for none)
/// and `env` is set besides.
pub fn machine(
    sandbox: &IsolatedEnv,
    providers: Option<&ubume_json::Value>,
    env: &[(&str, &str)],
) -> Host {
    let base = crate::app_overlays::screen_host(sandbox);
    let work = format!("{}/work", base.home);
    std::fs::create_dir_all(&work).expect("work folder");
    let mut variables = base.env.clone();
    for (name, value) in env {
        variables.set(name, value);
    }
    let host = Host::new(base.platform, variables, &base.home, &work);
    app_support::write(
        &format!("{}/.ubume-settings.json", host.home),
        r##"{"ui":{"theme":"custom","customTheme":{"accent":"#112233"}}}"##,
    );
    write_providers(
        &host,
        &providers.map_or_else(|| "{}".to_string(), ubume_json::stringify),
    );
    host
}

/// Saves `text` as the provider choices of the workspace.
pub fn write_providers(host: &Host, text: &str) {
    let workspace = resolve_workspace_root(host);
    app_support::write(
        &get_provider_workspace_config_file(host, &workspace, false),
        text,
    );
}

/// A key the way a parity script typed it, handed to the application as the terminal would:
/// first to the keys of the whole application, then to the composer and the open panel.
pub fn typed(text: &str) -> Step {
    let edit: fn(&mut Key) = match text {
        "\r" => |key| key.return_key = true,
        "\x1b[B" => |key| key.down_arrow = true,
        "\x1b[A" => |key| key.up_arrow = true,
        "\x1b[D" => |key| key.left_arrow = true,
        "\x1b[C" => |key| key.right_arrow = true,
        "\x1b[F" => |key| key.end = true,
        "\x1b[H" => |key| key.home = true,
        "\x1b[5~" => |key| key.page_up = true,
        "\x1b[6~" => |key| key.page_down = true,
        "\x1b" => |key| key.escape = true,
        _ => |_| {},
    };
    let named = !matches!(text, "r" | "j" | "k");
    let mut key = Key::default();
    edit(&mut key);
    let input = KeyInput {
        input: if named {
            String::new()
        } else {
            text.to_string()
        },
        key,
    };
    let text = text.to_string();
    call(move |app, cx| {
        let batch = vec![
            Delivery::Chunk(text.clone()),
            Delivery::Input {
                text: text.clone(),
                key: input,
            },
        ];
        ubume_cli::app::screen::input(app, cx, batch);
    })
}

/// The steps that open the screen a command names, once the application has settled.
pub fn opening(command: &str) -> Vec<Step> {
    let screen = match command {
        "/preferences" => ubume_core::session::types::Screen::Preferences,
        "/settings" => ubume_core::session::types::Screen::SettingsPanel,
        other => panic!("no screen for {other}"),
    };
    // Let what starts with the application (the model discovery) finish first.
    let mut steps: Vec<Step> = (0..10).map(|_| call(|_, _| {})).collect();
    steps.push(call(move |app, _| app.state.screen.set(screen)));
    steps
}

/// A single key.
pub fn key(edit: impl FnOnce(&mut Key)) -> KeyInput {
    let mut key = Key::default();
    edit(&mut key);
    KeyInput {
        input: String::new(),
        key,
    }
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

/// What a timed run left.
pub struct Timed {
    /// The screen after each snap, with everything written so far.
    pub pictures: Vec<Grid>,
    /// Everything the application wrote, at each snap.
    pub written: Vec<String>,
    pub app: App,
}

/// What a step of a timed run does at its time.
pub enum At {
    Do(Task<App>),
    Snap,
}

/// Runs `script`, each step at its own millisecond offset from the start, on a terminal of
/// `columns` by `rows`. `graphics` gives the terminal a startup image channel and `color_bits`
/// the output's color depth.
pub fn run_timed(
    host: &Host,
    columns: u16,
    rows: u16,
    color_bits: Option<u32>,
    graphics: Option<SharedGraphics>,
    script: Vec<(u64, At)>,
) -> Timed {
    let time = ManualClock::new(1_765_000_000_000.0);
    let clock: Arc<dyn Clock> = Arc::new(time.clone());
    let mut app = App::new(Startup {
        host: Arc::new(host.clone()),
        clock: Arc::clone(&clock),
        launch_args: parse_launch_args::<&str>(&[]).expect("valid arguments"),
        launch_context: Default::default(),
        registry: ProviderRegistry::new(host.clone(), Arc::new(SystemHttp), clock),
        provider_override: None,
        viewport: create_terminal_viewport(Some(columns), Some(rows), None, false),
        output: Output {
            is_tty: true,
            color_bits,
        },
        version: "0.1.18".to_string(),
    });
    let written = Written::default();
    let terminal = Terminal::new(
        Box::new(Fixed(Size { columns, rows })),
        Box::new(written.clone()),
        RenderOptions::default(),
        graphics,
    );
    let loop_clock = LoopClock::Manual(driver::ManualClock::following(&time));
    let mut cx = Cx::new(
        Arc::new(host.clone()),
        Arc::new(time.clone()),
        terminal,
        loop_clock,
    );
    let pictures = Rc::new(RefCell::new(Vec::new()));
    let texts = Rc::new(RefCell::new(Vec::new()));
    let (taken, kept) = (pictures.clone(), texts.clone());
    cx.next_turn(move |_, cx| {
        for (at, step) in script {
            let delay = Duration::from_millis(at);
            match step {
                At::Do(action) => {
                    cx.set_timeout(delay, action);
                }
                At::Snap => {
                    let written = written.clone();
                    let (taken, kept) = (taken.clone(), kept.clone());
                    cx.set_timeout(delay, move |_, _| {
                        let bytes = written.0.lock().expect("written").clone();
                        let text = String::from_utf8_lossy(&bytes).to_string();
                        taken
                            .borrow_mut()
                            .push(Grid::from_ansi(&text, columns, rows));
                        kept.borrow_mut().push(text);
                    });
                }
            }
        }
    });
    run(&mut app, &mut cx).expect("the loop runs");
    let pictures = pictures.borrow().clone();
    let written = texts.borrow().clone();
    Timed {
        pictures,
        written,
        app,
    }
}

/// An image channel whose terminal confirmed kitty graphics with placeholders and told its cell
/// size, as the startup probe's reply does.
pub fn kitty_channel() -> SharedGraphics {
    use ubume_core::terminal::startup_graphics::{StartupGraphicsChannel, StartupGraphicsOptions};
    let mut channel = StartupGraphicsChannel::new(StartupGraphicsOptions::default());
    channel.probe(false);
    channel.handle_reply("\x1b_Gi=314159;OK\x1b\\\x1bP>|kitty(0.35.2)\x1b\\\x1b[6;20;10t");
    Rc::new(RefCell::new(channel))
}

/// A channel that asked its question and has no answer yet.
pub fn silent_channel() -> SharedGraphics {
    use ubume_core::terminal::startup_graphics::{StartupGraphicsChannel, StartupGraphicsOptions};
    let mut channel = StartupGraphicsChannel::new(StartupGraphicsOptions::default());
    channel.probe(false);
    Rc::new(RefCell::new(channel))
}

/// A step for [`run_timed`] that runs a handler.
pub fn at(action: impl FnOnce(&mut App, &mut Cx<App>) + 'static) -> At {
    At::Do(Box::new(action))
}

/// A step for [`run_timed`] that types `text`.
pub fn at_typed(text: &str) -> At {
    match typed(text) {
        Step::Do(action) => At::Do(action),
        Step::Snap => At::Snap,
    }
}

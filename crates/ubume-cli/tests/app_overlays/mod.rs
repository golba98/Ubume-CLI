//! Runs the application on a terminal of any size and takes pictures of it while a panel is
//! open. (`app_support` fixes the size at 100 by 30 and only shows the screen after exit.)
#![allow(dead_code, reason = "each test file uses some of these")]

use serde::Deserialize;
use std::cell::RefCell;
use std::io;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ubume_cli::app::App;
use ubume_cli::app::state::app_state::{Output, Startup};
use ubume_cli::runtime::driver;
use ubume_cli::runtime::event_loop::{Cx, LoopClock, run};
use ubume_cli::runtime::terminal::{Device, Terminal};
use ubume_core::clock::{Clock, ManualClock};
use ubume_core::config::launch_args::parse_launch_args;
use ubume_core::http::SystemHttp;
use ubume_core::provider_runtime::registry::ProviderRegistry;
use ubume_core::{Env, Host};
use ubume_term::RenderOptions;
use ubume_term::input::{Key, KeyInput};
use ubume_term::sys::Size;
use ubume_testkit::{Grid, IsolatedEnv};
use ubume_ui::layout::create_terminal_viewport;

/// What a handler step runs.
pub type Action = Box<dyn FnOnce(&mut App, &mut Cx<App>)>;

/// What a script does at each of its steps.
pub enum Step {
    /// Runs as a handler of the application.
    Do(Action),
    /// Takes a picture of the screen.
    Snap,
}

/// A step that opens a screen through the application's own routing.
pub fn call(action: impl FnOnce(&mut App, &mut Cx<App>) + 'static) -> Step {
    Step::Do(Box::new(action))
}

/// A step that sends one key to the open panel.
pub fn press(input: &str, edit: impl FnOnce(&mut Key)) -> Step {
    let mut key = Key::default();
    edit(&mut key);
    let input = KeyInput {
        input: input.to_string(),
        key,
    };
    Step::Do(Box::new(move |app, cx| {
        ubume_cli::app::overlays::overlay_panels::input(app, cx, &input)
    }))
}

/// The Down key.
pub fn down() -> Step {
    press("", |key| key.down_arrow = true)
}

/// The Up key.
pub fn up() -> Step {
    press("", |key| key.up_arrow = true)
}

/// The Enter key.
pub fn enter() -> Step {
    press("", |key| key.return_key = true)
}

/// The Escape key.
pub fn escape() -> Step {
    press("", |key| key.escape = true)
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
    /// The screen at the end.
    pub screen: ubume_core::session::types::Screen,
    /// The application, as the loop left it.
    pub app: App,
}

/// Runs `script` on a terminal of `columns` by `rows`, one step per 100 ms.
pub fn run_script(host: &Host, columns: u16, rows: u16, script: Vec<Step>) -> Ran {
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
            let delay = Duration::from_millis(100 * (index as u64 + 1));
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
    run(&mut app, &mut cx).expect("the loop runs");
    let screen = *app.state.screen.get();
    let pictures = pictures.borrow().clone();
    Ran {
        pictures,
        screen,
        app,
    }
}

/// The notices in the transcript, as title and text.
pub fn notices(app: &App) -> Vec<(String, String)> {
    use ubume_core::session::types::TimelineEvent;
    app.session
        .drawn_static_events()
        .iter()
        .chain(app.session.drawn_active_events())
        .filter_map(|event| match event {
            TimelineEvent::System(notice) => Some((notice.title.clone(), notice.content.clone())),
            TimelineEvent::Error(notice) => Some((notice.title.clone(), notice.content.clone())),
            _ => None,
        })
        .collect()
}

/// Puts the level into Codex's configuration that the reference uses, and shows, where nobody
/// chose one. Ubume has none of its own since the redesign.
pub fn use_the_references_level(host: &Host) {
    let codex = host.env.get("CODEX_HOME").expect("a folder");
    crate::app_support::write(
        &format!("{codex}/config.toml"),
        "model_reasoning_effort = \"high\"\n",
    );
}

/// The machine the parity scripts' `isolate()` describes: nothing on the path, and Codex and
/// Claude Code configured to files that do not exist.
pub fn screen_host(sandbox: &IsolatedEnv) -> Host {
    let root = sandbox.root().display().to_string();
    let plain = crate::app_support::host(sandbox);
    let missing = format!("{root}/missing-executable");
    let mut variables: Vec<(String, String)> = [
        "PATH",
        "HOME",
        "USERPROFILE",
        "UBUME_DATA_DIR",
        "CODEX_HOME",
        "CLAUDE_CONFIG_DIR",
        "VIBE_HOME",
        "UBUME_CHANNEL",
    ]
    .iter()
    .filter_map(|name| Some((name.to_string(), plain.env.get(name)?.to_string())))
    .collect();
    for name in ["CODEX_EXECUTABLE", "CLAUDE_EXECUTABLE"] {
        variables.push((name.to_string(), missing.clone()));
    }
    variables.push(("UBUME_PLAN_DIR".to_string(), format!("{root}/plans")));
    use_the_references_level(&plain);
    Host::new(
        plain.platform,
        Env::from_pairs(plain.platform, variables),
        &plain.home,
        &format!("{root}/project"),
    )
}

/// One screen of the reference, as a parity script recorded it.
#[derive(Deserialize)]
pub struct Frame {
    pub name: String,
    pub columns: u16,
    pub rows: u16,
    pub ansi: String,
}

/// The last `rows` rows of everything the reference wrote, replayed on a terminal tall
/// enough to keep it all: the live frame is the bottom of the output.
pub fn reference_screen(frame: &Frame) -> Grid {
    let tall = Grid::from_ansi(&frame.ansi, frame.columns, 600);
    let used = tall
        .rows
        .iter()
        .rposition(|row| row.iter().any(|cell| cell.text != " "))
        .map_or(0, |last| last + 1);
    let start = used.saturating_sub(usize::from(frame.rows));
    let mut rows = tall.rows[start..used].to_vec();
    while rows.len() < usize::from(frame.rows) {
        rows.push(tall.rows[0].iter().map(|_| blank()).collect());
    }
    Grid {
        columns: frame.columns,
        rows,
    }
}

fn blank() -> ubume_testkit::Cell {
    Grid::from_ansi(" ", 1, 1).rows[0][0].clone()
}

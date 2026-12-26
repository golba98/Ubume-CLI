//! Runs a plan on a terminal of any size: one action after the other, each once the screen has
//! been drawn for the one before. The application's own clock is frozen at the first moment,
//! as the parity scripts freeze `Date.now`; the loop's timers move only while the plan waits.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

use ubume_cli::app::App;
use ubume_cli::app::state::app_state::{Output, Startup};
use ubume_cli::runtime::driver;
use ubume_cli::runtime::event_loop::{Cx, LoopClock, run};
use ubume_cli::runtime::terminal::Terminal;
use ubume_core::Host;
use ubume_core::clock::{Clock, ManualClock, Millis};
use ubume_core::config::launch_args::parse_launch_args;
use ubume_core::http::SystemHttp;
use ubume_core::provider_runtime::registry::ProviderRegistry;
use ubume_core::providers::types::BackendProvider;
use ubume_term::RenderOptions;
use ubume_term::sys::Size;
use ubume_testkit::Grid;
use ubume_ui::layout::create_terminal_viewport;

use super::{Fixed, Ran, Written};

/// The first moment of every run, as the parity scripts have it.
pub const START: Millis = 1_765_000_000_000.0;

/// What the application reads the time of day from: it never moves.
struct Frozen(ManualClock);

impl Clock for Frozen {
    fn now_ms(&self) -> Millis {
        START
    }
    fn instant(&self) -> Instant {
        self.0.instant()
    }
}

/// Something the test does to the running app.
pub type Deed = Box<dyn FnOnce(&mut App, &mut Cx<App>)>;

/// Something that comes true in the running app.
pub type Condition = Box<dyn Fn(&App) -> bool>;

/// What a plan does next.
pub enum Action {
    /// Runs as a handler of the application.
    Do(Deed),
    /// Takes a picture of everything written since the previous one.
    Snap,
    /// Lets real time pass, with the loop's clock running along at the same speed.
    Pace(Duration),
    /// Lets time pass in the same way until the screen shows this text.
    See(&'static str),
    /// Lets time pass in the same way until the application is in the state described.
    Until(&'static str, Condition),
}

/// How long [`Action::See`] and [`Action::Until`] wait. A program the application starts can be slow to begin on a
/// busy machine.
const SEE_LIMIT: Duration = Duration::from_secs(60);

/// How long a whole plan may take. The loop runs for as long as a provider does, so one that
/// waits for an answer nobody gives any more would keep a test going for ever.
const PLAN_LIMIT: Duration = Duration::from_secs(300);

/// What an action can reach: the pictures and the clock.
#[derive(Clone)]
pub struct Stage {
    written: Written,
    time: ManualClock,
    pictures: Rc<RefCell<Vec<String>>>,
    taken: Rc<RefCell<usize>>,
}

impl Stage {
    /// Everything the application has written so far, as text.
    pub fn output(&self) -> String {
        String::from_utf8_lossy(&self.written.0.lock().expect("written")).to_string()
    }

    /// What the screen shows now, after `columns` by `rows` of everything written.
    pub fn screen(&self, columns: u16, rows: u16) -> Grid {
        Grid::from_ansi(&self.output(), columns, rows)
    }
}

struct Plan {
    size: (u16, u16),
    actions: RefCell<VecDeque<Action>>,
    stage: Stage,
}

fn proceed(cx: &mut Cx<App>, plan: Rc<Plan>) {
    cx.next_turn(move |app, cx| {
        let Some(action) = plan.actions.borrow_mut().pop_front() else {
            return;
        };
        match action {
            Action::Do(action) => {
                action(app, cx);
                proceed(cx, plan);
            }
            Action::Snap => {
                let all = plan.stage.output();
                let mut taken = plan.stage.taken.borrow_mut();
                let delta = all.get(*taken..).unwrap_or_default().to_string();
                *taken = all.len();
                plan.stage.pictures.borrow_mut().push(delta);
                proceed(cx, Rc::clone(&plan));
            }
            Action::Pace(real) => pace(cx, plan, Instant::now(), real),
            Action::See(wanted) => see(cx, plan, Instant::now(), wanted),
            Action::Until(what, holds) => until(cx, plan, Instant::now(), what, holds),
        }
    });
}

/// Passes `real` time in small steps, each of them taking its turn behind what is waiting.
fn pace(cx: &mut Cx<App>, plan: Rc<Plan>, started: Instant, real: Duration) {
    cx.set_timeout(Duration::ZERO, move |_, cx| {
        if started.elapsed() >= real {
            proceed(cx, plan);
            return;
        }
        step(cx, &plan);
        pace(cx, plan, started, real);
    });
}

/// Passes time as [`pace`] does until the screen shows `wanted`.
fn see(cx: &mut Cx<App>, plan: Rc<Plan>, started: Instant, wanted: &'static str) {
    cx.set_timeout(Duration::ZERO, move |_, cx| {
        let (columns, rows) = plan.size;
        let screen = plan.stage.screen(columns, rows).text().join("\n");
        if screen.contains(wanted) {
            proceed(cx, plan);
            return;
        }
        assert!(
            started.elapsed() < SEE_LIMIT,
            "the screen never showed {wanted:?}:\n{screen}"
        );
        step(cx, &plan);
        see(cx, plan, started, wanted);
    });
}

/// Passes time as [`pace`] does until `holds` is true.
fn until(cx: &mut Cx<App>, plan: Rc<Plan>, started: Instant, what: &'static str, holds: Condition) {
    cx.set_timeout(Duration::ZERO, move |app, cx| {
        if holds(app) {
            proceed(cx, plan);
            return;
        }
        assert!(started.elapsed() < SEE_LIMIT, "never came true: {what}");
        step(cx, &plan);
        until(cx, plan, started, what, holds);
    });
}

/// Lets a moment pass. The loop's clock moves with every step, and a redraw the renderer held
/// back is written when its time has come, as it is while the reference waits: a step that is
/// always due would otherwise keep the loop from ever getting to the renderer's own deadline.
fn step(cx: &mut Cx<App>, plan: &Plan) {
    std::thread::sleep(Duration::from_millis(2));
    plan.stage.time.advance(Duration::from_millis(2));
    let now = cx.now();
    // A broken pipe shows as the loop's own exit later; here there is nothing to report.
    let _ = cx.terminal.flush(now);
}

/// Fails the test on the loop's own thread once `limit` has passed, unless what is returned was
/// dropped before.
fn end_after(cx: &Cx<App>, limit: Duration) -> Sender<()> {
    let poster = cx.poster();
    let (watched, over) = channel::<()>();
    std::thread::spawn(move || {
        if over.recv_timeout(limit) == Err(RecvTimeoutError::Timeout) {
            poster.post(move |_, _| panic!("the application was still running after {limit:?}"));
        }
    });
    watched
}

/// Runs `plan` and returns the application and, for every [`Action::Snap`], what was written
/// since the one before.
pub fn run_plan(
    host: &Host,
    columns: u16,
    rows: u16,
    provider: Option<Arc<dyn BackendProvider>>,
    build: impl FnOnce(&Stage) -> Vec<Action>,
) -> (Ran, Vec<String>) {
    let time = ManualClock::new(START);
    let clock: Arc<dyn Clock> = Arc::new(Frozen(time.clone()));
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
    let stage = Stage {
        written,
        time,
        pictures: Rc::default(),
        taken: Rc::default(),
    };
    let plan = Rc::new(Plan {
        size: (columns, rows),
        actions: RefCell::new(build(&stage).into()),
        stage: stage.clone(),
    });
    proceed(&mut cx, plan);
    let watched = end_after(&cx, PLAN_LIMIT);
    let exit = run(&mut app, &mut cx).expect("the loop runs");
    drop(watched);
    let pictures = stage.pictures.borrow().clone();
    (
        Ran {
            pictures: Vec::new(),
            app,
            exit,
        },
        pictures,
    )
}

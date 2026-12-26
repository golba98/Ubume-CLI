//! The application loop with a small application in it: what makes up a batch, when it is
//! drawn, and who has the terminal.

use std::cell::RefCell;
use std::io;
use std::rc::Rc;
use std::sync::{Arc, mpsc};
use std::time::Duration;

use ubume_cli::runtime::driver::{ManualClock, SystemClock};
use ubume_cli::runtime::effects::Effect;
use ubume_cli::runtime::event_loop::{Application, Cx, Exit, LoopClock, Message, run};
use ubume_cli::runtime::input::Delivery;
use ubume_cli::runtime::later::Later;
use ubume_cli::runtime::state::State;
use ubume_cli::runtime::terminal::{Device, Terminal};
use ubume_core::Host;
use ubume_core::clock::{self, SystemClock as WallClock};
use ubume_term::sys::{Signal, Size};
use ubume_term::{Frame, Line, RenderOptions};

/// What happened, in order: what the device was told, what was drawn and what tests note.
type Log = Rc<RefCell<Vec<String>>>;

struct FakeDevice {
    log: Log,
    size: Rc<RefCell<Option<Size>>>,
}

impl Device for FakeDevice {
    fn size(&self) -> Option<Size> {
        *self.size.borrow()
    }
    fn take_keyboard(&mut self) -> io::Result<()> {
        self.log.borrow_mut().push("keyboard taken".into());
        Ok(())
    }
    fn release_keyboard(&mut self) {
        self.log.borrow_mut().push("keyboard released".into());
    }
}

/// Counts arrow keys with `count + 1`, as a list does with its selection; `double` follows
/// it through an effect.
struct Counter {
    log: Log,
    count: State<u64>,
    double: State<u64>,
    doubled: Effect<u64>,
    size: State<Option<(u16, u16)>>,
}

impl Counter {
    fn note(&self, text: impl Into<String>) {
        self.log.borrow_mut().push(text.into());
    }

    fn lines(&self) -> Vec<String> {
        self.log.borrow().clone()
    }
}

impl Application for Counter {
    fn commit(&mut self) -> bool {
        // Every state commits, whatever the ones before it did.
        self.count.commit() | self.double.commit() | self.size.commit()
    }

    fn effects(&mut self, _cx: &mut Cx<Self>) {
        let count = *self.count.get();
        if self.doubled.due(count) {
            self.double.set(count * 2);
        }
    }

    fn present(&mut self, cx: &mut Cx<Self>) {
        let text = format!("{} doubled is {}", self.count.get(), self.double.get());
        if cx.terminal.is_suspended() {
            self.note("not drawn");
        } else {
            self.note(format!("draw {text}"));
        }
        let frame = Frame::Main {
            generation: 1,
            history: &[],
            live: &[Line::plain(text)],
            clear: None,
            at_once: false,
        };
        cx.terminal.present(frame, cx.now()).expect("drawn");
    }

    fn input(&mut self, cx: &mut Cx<Self>, batch: Vec<Delivery>) {
        for delivery in batch {
            let Delivery::Input { key, .. } = delivery else {
                continue;
            };
            if key.key.up_arrow {
                self.count.set(self.count.get() + 1);
            } else if key.key.escape {
                self.note("escape");
            } else if key.input == "q" {
                self.count.set(100);
                cx.exit(7);
            }
        }
    }

    fn ended(&mut self, _cx: &mut Cx<Self>) {
        self.note("ended");
    }

    fn resized(&mut self, _cx: &mut Cx<Self>, size: Option<Size>) {
        self.size.set(size.map(|size| (size.columns, size.rows)));
        self.note(format!("resized {:?}", self.size.latest()));
    }
}

const UP: &str = "\u{1b}[A";

struct Setup {
    app: Counter,
    cx: Cx<Counter>,
    size: Rc<RefCell<Option<Size>>>,
}

fn setup(clock: LoopClock) -> Setup {
    let log = Log::default();
    let size = Rc::new(RefCell::new(Some(Size {
        columns: 40,
        rows: 10,
    })));
    let device = FakeDevice {
        log: log.clone(),
        size: size.clone(),
    };
    let out = Box::new(io::sink());
    let terminal = Terminal::new(Box::new(device), out, RenderOptions::default(), None);
    let host = Arc::new(Host::current());
    let app = Counter {
        log,
        count: State::new(0),
        double: State::new(0),
        doubled: Effect::new(),
        size: State::new(None),
    };
    let cx = Cx::new(host, Arc::new(WallClock), terminal, clock);
    Setup { app, cx, size }
}

fn manual() -> Setup {
    setup(LoopClock::Manual(ManualClock::following(
        &clock::ManualClock::new(0.0),
    )))
}

fn type_keys(cx: &Cx<Counter>, text: &str) {
    cx.poster().send(Message::Input(text.as_bytes().to_vec()));
}

#[test]
fn the_keys_of_one_read_see_the_drawn_state_and_are_drawn_once() {
    let Setup {
        mut app, mut cx, ..
    } = manual();
    type_keys(&cx, &UP.repeat(3));
    type_keys(&cx, UP);
    assert_eq!(run(&mut app, &mut cx).unwrap(), Exit::Idle);
    assert_eq!(
        app.lines(),
        [
            "keyboard taken",
            "draw 0 doubled is 0",
            "draw 1 doubled is 2",
            "draw 2 doubled is 4",
            "keyboard released",
        ]
    );
}

#[test]
fn a_settled_continuation_runs_after_the_frame_and_before_anything_else() {
    let Setup {
        mut app, mut cx, ..
    } = manual();
    cx.poster().post(|app, cx| {
        app.count.set(1);
        cx.next_turn(|app, _| {
            app.note(format!("continues at {}", app.count.get()));
            app.count.set(5);
        });
        app.note("handler ends");
    });
    cx.poster().post(|app, _| app.note("the next message"));
    run(&mut app, &mut cx).unwrap();
    assert_eq!(
        app.lines()[2..6],
        [
            "handler ends",
            "draw 1 doubled is 2",
            "continues at 1",
            "draw 5 doubled is 10",
        ]
    );
    assert_eq!(app.lines()[6], "the next message");
}

#[test]
fn timers_fire_in_order_and_can_be_removed_from_inside() {
    let Setup {
        mut app, mut cx, ..
    } = manual();
    let ms = Duration::from_millis;
    let start = cx.now();
    let removed = cx.set_timeout(ms(20), |app, _| app.note("never"));
    cx.set_timeout(ms(10), move |app, cx| {
        app.note("timeout");
        cx.clear_timer(removed);
    });
    let id = Rc::new(RefCell::new(None));
    let (own, mut ticks) = (id.clone(), 0);
    *id.borrow_mut() = Some(cx.set_interval(ms(30), move |app, cx| {
        ticks += 1;
        app.note(format!("tick {ticks}"));
        if ticks == 3 {
            cx.clear_timer_in(&mut own.borrow_mut());
        }
    }));
    assert_eq!(run(&mut app, &mut cx).unwrap(), Exit::Idle);
    assert_eq!(app.lines()[2..6], ["timeout", "tick 1", "tick 2", "tick 3"]);
    assert_eq!(cx.now() - start, ms(90));
}

#[test]
fn a_lone_escape_is_delivered_once_nothing_follows_it() {
    let Setup {
        mut app, mut cx, ..
    } = manual();
    type_keys(&cx, "\u{1b}");
    let start = cx.now();
    run(&mut app, &mut cx).unwrap();
    assert!(app.lines().contains(&"escape".to_string()));
    assert!(cx.now() > start);
}

#[test]
fn leaving_draws_the_last_state_and_gives_the_terminal_back() {
    let Setup {
        mut app, mut cx, ..
    } = manual();
    type_keys(&cx, "q");
    type_keys(&cx, UP);
    assert_eq!(run(&mut app, &mut cx).unwrap(), Exit::Code(7));
    assert_eq!(
        app.lines()[2..],
        ["draw 100 doubled is 200", "keyboard released", "ended"]
    );
}

#[test]
fn signals_and_a_lost_terminal_end_the_application() {
    for (message, code) in [
        (Message::Signal(Signal::Interrupt), 0),
        (Message::Signal(Signal::Terminate), 0),
        (Message::Signal(Signal::Hangup), 129),
        (Message::Input(Vec::new()), 129),
    ] {
        let Setup {
            mut app, mut cx, ..
        } = manual();
        cx.poster().send(message);
        assert_eq!(run(&mut app, &mut cx).unwrap(), Exit::Code(code));
        let lines = app.lines();
        assert_eq!(lines[lines.len() - 2..], ["keyboard released", "ended"]);
    }
}

#[test]
fn a_burst_of_resizes_applies_the_first_and_the_last_size() {
    let Setup {
        mut app,
        mut cx,
        size,
    } = manual();
    for columns in [50, 60, 70] {
        let size = size.clone();
        cx.next_turn(move |_, cx| {
            *size.borrow_mut() = Some(Size { columns, rows: 10 });
            cx.poster().send(Message::Signal(Signal::Resize));
        });
    }
    // The terminal already has its last size when the first notification is handled.
    run(&mut app, &mut cx).unwrap();
    let resized: Vec<_> = app
        .lines()
        .into_iter()
        .filter(|line| line.starts_with("resized"))
        .collect();
    assert_eq!(resized, ["resized Some((70, 10))"; 2]);
}

#[test]
fn another_program_has_the_terminal_until_its_work_is_done() {
    let Setup {
        mut app, mut cx, ..
    } = setup(LoopClock::System(SystemClock));
    let (finish, finished) = mpsc::channel::<()>();
    cx.poster().post(move |app, cx| {
        app.note("lend");
        cx.lend_terminal(
            "editor",
            move || finished.recv().map_or("lost", |()| "edited"),
            |app, cx, text| {
                app.note(format!(
                    "{text}, have it back: {}",
                    !cx.terminal.is_suspended()
                ));
                app.count.set(9);
                cx.exit(0);
            },
        )
        .expect("lent");
        // The application goes on in the meantime.
        cx.poster().post(move |app, _| {
            app.count.set(1);
            finish.send(()).expect("the editor is waiting");
        });
    });
    assert_eq!(run(&mut app, &mut cx).unwrap(), Exit::Code(0));
    assert_eq!(
        app.lines()[2..],
        [
            "lend",
            "keyboard released",
            "not drawn",
            "keyboard taken",
            "edited, have it back: true",
            "draw 9 doubled is 18",
            "keyboard released",
            "ended",
        ]
    );
}

#[test]
fn everyone_who_waits_for_an_outcome_gets_it_once_in_order_and_after_the_frame() {
    let Setup {
        mut app, mut cx, ..
    } = manual();
    cx.next_turn(|app, cx| {
        let stopped = Later::new();
        for name in ["first", "second"] {
            stopped.then(cx, move |app: &mut Counter, _, code: u64| {
                app.note(format!("{name} got {code} at {}", app.count.get()));
                app.count.set(app.count.get() + 1);
            });
        }
        let doubled = stopped.map(cx, |_, _, code| code * 2);
        assert_eq!((stopped.value(), doubled.value()), (None, None));
        app.note("settling");
        stopped.settle(cx, 3);
        stopped.settle(cx, 4);
        assert_eq!(stopped.value(), Some(3));
        assert_eq!(doubled.value(), None, "nothing runs inside settle");
        doubled.then(cx, move |app, cx, value| {
            app.note(format!("doubled {value}"));
            stopped.then(cx, |app, _, code| app.note(format!("late got {code}")));
        });
    });
    assert_eq!(run(&mut app, &mut cx).expect("runs"), Exit::Idle);
    let lines = app.lines();
    let from = lines.iter().position(|line| line == "settling");
    assert_eq!(
        lines[from.expect("settled") + 1..lines.len() - 1],
        [
            "first got 3 at 0",
            "draw 1 doubled is 2",
            "second got 3 at 1",
            "draw 2 doubled is 4",
            "doubled 6",
            "late got 3",
        ]
    );
}

#[test]
fn work_on_another_thread_can_be_followed_by_what_only_this_thread_holds() {
    let Setup {
        mut app, mut cx, ..
    } = setup(LoopClock::System(SystemClock));
    let only_here = Rc::new(RefCell::new(Vec::new()));
    let seen = Rc::clone(&only_here);
    let answer = cx.later("answer", || 42_u64);
    answer.then(&mut cx, move |_, cx, value| {
        seen.borrow_mut().push(value);
        cx.exit(0);
    });
    assert_eq!(run(&mut app, &mut cx).expect("runs"), Exit::Code(0));
    assert_eq!(*only_here.borrow(), [42]);
}

#[test]
fn on_a_manual_clock_work_on_another_thread_takes_no_time() {
    let Setup {
        mut app, mut cx, ..
    } = manual();
    cx.next_turn(|_, cx| {
        cx.set_timeout(Duration::from_millis(1), |app: &mut Counter, _| {
            app.note("a millisecond later");
        });
        let slow = || std::thread::sleep(Duration::from_millis(30));
        cx.spawn("slow", slow, |app, _, ()| app.note("the work is done"));
    });
    assert_eq!(run(&mut app, &mut cx).expect("runs"), Exit::Idle);
    let lines = app.lines();
    let order = ["the work is done", "a millisecond later"].map(|note| {
        let at = lines.iter().position(|line| line == note);
        at.expect("noted")
    });
    assert!(order[0] < order[1], "{lines:?}");
}

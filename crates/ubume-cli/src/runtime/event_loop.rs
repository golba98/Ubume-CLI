//! The application's loop, and what code running in it can ask for.
//!
//! The reference is a React application on a JavaScript event loop; this is the part of both
//! that its code can notice. One thread runs everything that touches the application, one
//! *batch* at a time: the keys of one read, a timer, a result from a worker. After a batch the
//! state changes it made show together ([`State`](super::state::State)), effects run until
//! nothing changes any more, and one frame is drawn.
//!
//! Porting a function that `await`s means cutting it at each `await`. What follows becomes a
//! closure that receives the application again:
//!
//! - the awaited work blocks (a process, a request, the disk): [`Cx::spawn`];
//! - it reports along the way, or comes from a thread that already exists: a [`Poster`];
//! - it is a timer: [`Cx::set_timeout`];
//! - it is already settled: [`Cx::next_turn`];
//! - others wait for it too, or may: a [`Later`].
//!
//! As in the reference, other batches run in between, so a continuation has to check whether
//! it still matters (the run, generation or clear epoch it started under). Values the
//! reference's closure captured before the `await` are captured by the closure here too.

use std::any::Any;
use std::collections::{HashMap, VecDeque};
use std::io;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender};
use std::time::{Duration, Instant};

use ubume_core::Host;
use ubume_core::clock::Clock as WallClock;
use ubume_term::sys::{Signal, Size};

use super::driver::{Clock, Driver, Event, ManualClock, SystemClock, Waited};
use super::input::Delivery;
use super::later::Later;
use super::screen::ResizeStep;
use super::terminal::Terminal;
use crate::interactive::SIGNAL_EXIT_CODE;

/// The exit code when the terminal went away.
pub const HANGUP_EXIT_CODE: u8 = 129;

/// How often effects may change state again before the loop draws anyway. An effect that
/// changes what it depends on every time is a bug; it must not hang the interface.
const EFFECT_ROUNDS: usize = 50;

/// What the loop needs from the application.
pub trait Application: Sized + 'static {
    /// Makes the changes of the last batch the drawn state. Returns whether anything changed.
    fn commit(&mut self) -> bool;

    /// Builds the frame for the drawn state. Runs again when an effect changes the state.
    fn draw(&mut self, _cx: &mut Cx<Self>) {}

    /// Runs the effects whose dependencies changed, in the reference's order.
    fn effects(&mut self, cx: &mut Cx<Self>);

    /// Shows the last frame built, through [`Cx::terminal`]: once for every batch.
    fn present(&mut self, cx: &mut Cx<Self>);

    /// Handles everything one read of the terminal brought.
    fn input(&mut self, cx: &mut Cx<Self>, batch: Vec<Delivery>);

    /// The terminal has a new size; see [`apply_size`](super::screen::apply_size).
    fn resized(&mut self, cx: &mut Cx<Self>, size: Option<Size>);

    /// The application has ended and the terminal is given back. Nothing is drawn any more.
    fn ended(&mut self, _cx: &mut Cx<Self>) {}

    /// The terminal answered what it can do with images.
    fn graphics_changed(&mut self, _cx: &mut Cx<Self>) {}
}

/// Something to do with the application, on its thread.
pub type Task<A> = Box<dyn FnOnce(&mut A, &mut Cx<A>)>;

/// A task from another thread.
type PostedTask<A> = Box<dyn FnOnce(&mut A, &mut Cx<A>) + Send>;

/// What follows work on another thread, given the work's result.
type Continuation<A> = Box<dyn FnOnce(&mut A, &mut Cx<A>, Box<dyn Any + Send>)>;

/// What arrives from outside the application's thread.
pub enum Message<A: Application> {
    /// Bytes read from the terminal; none means the terminal is gone.
    Input(Vec<u8>),
    Signal(Signal),
    /// Work for the application's thread.
    Task(PostedTask<A>),
}

/// Sends work to the application's thread, from any thread.
pub struct Poster<A: Application> {
    sender: Sender<Message<A>>,
}

impl<A: Application> Clone for Poster<A> {
    fn clone(&self) -> Self {
        Self {
            sender: self.sender.clone(),
        }
    }
}

impl<A: Application> Poster<A> {
    /// Runs `task` on the application's thread, as a batch of its own, after everything
    /// posted before it. Dropped when the application has ended.
    pub fn post(&self, task: impl FnOnce(&mut A, &mut Cx<A>) + Send + 'static) {
        self.send(Message::Task(Box::new(task)));
    }

    /// Sends a message. Returns whether the application is still there to receive it.
    pub fn send(&self, message: Message<A>) -> bool {
        self.sender.send(message).is_ok()
    }
}

/// Names a timer, for [`Cx::clear_timer`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TimerId(u64);

type Repeat<A> = Box<dyn FnMut(&mut A, &mut Cx<A>)>;

enum TimerTask<A: Application> {
    Once(Task<A>),
    Every(Repeat<A>),
}

/// The real clock, or a test's.
#[derive(Debug, Clone)]
pub enum LoopClock {
    System(SystemClock),
    Manual(ManualClock),
}

impl Clock for LoopClock {
    fn now(&self) -> Instant {
        match self {
            LoopClock::System(clock) => clock.now(),
            LoopClock::Manual(clock) => clock.now(),
        }
    }

    fn wait<M>(&mut self, inbox: &Receiver<M>, deadline: Option<Instant>) -> Waited<M> {
        match self {
            LoopClock::System(clock) => clock.wait(inbox, deadline),
            LoopClock::Manual(clock) => clock.wait(inbox, deadline),
        }
    }
}

/// How the application ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Exit {
    /// With this exit code.
    Code(u8),
    /// A [`ManualClock`] ran out of things to wait for: how a test's loop ends.
    Idle,
}

/// What application code can reach besides the application: passed to every handler.
pub struct Cx<A: Application> {
    /// The platform, environment and folders of this run.
    pub host: Arc<Host>,
    /// The time of day.
    pub wall: Arc<dyn WallClock>,
    pub terminal: Terminal,
    driver: Driver<Message<A>, TimerId, LoopClock>,
    timers: HashMap<TimerId, TimerTask<A>>,
    next_timer: u64,
    /// What follows each piece of work on another thread. It stays here, so it may hold things
    /// that cannot leave the application's thread.
    working: HashMap<u64, Continuation<A>>,
    next_work: u64,
    /// Continuations of things that were already settled.
    settled: VecDeque<Task<A>>,
    exit: Option<Exit>,
    /// Whether the last batch before `exit` stays undrawn.
    undrawn: bool,
}

impl<A: Application> Cx<A> {
    /// The surroundings of an application about to [`run`].
    pub fn new(
        host: Arc<Host>,
        wall: Arc<dyn WallClock>,
        terminal: Terminal,
        clock: LoopClock,
    ) -> Self {
        Self {
            host,
            wall,
            terminal,
            driver: Driver::with_clock(clock),
            timers: HashMap::new(),
            next_timer: 1,
            working: HashMap::new(),
            next_work: 1,
            settled: VecDeque::new(),
            exit: None,
            undrawn: false,
        }
    }

    /// The time, for deadlines and elapsed time.
    pub fn now(&self) -> Instant {
        self.driver.now()
    }

    /// A handle for other threads.
    pub fn poster(&self) -> Poster<A> {
        Poster {
            sender: self.driver.sender(),
        }
    }

    /// Runs `work` on a thread of its own, then `done` with its result on the application's
    /// thread. `name` shows in debuggers and crash reports.
    pub fn spawn<T: Send + 'static>(
        &mut self,
        name: &str,
        work: impl FnOnce() -> T + Send + 'static,
        done: impl FnOnce(&mut A, &mut Cx<A>, T) + 'static,
    ) {
        let id = self.next_work;
        self.next_work += 1;
        self.working.insert(
            id,
            Box::new(move |app, cx, result| {
                if let Ok(result) = result.downcast::<T>() {
                    done(app, cx, *result);
                }
            }),
        );
        let poster = self.poster();
        std::thread::Builder::new()
            .name(format!("ubume-{name}"))
            .spawn(move || {
                let result: Box<dyn Any + Send> = Box::new(work());
                poster.post(move |app, cx| {
                    if let Some(done) = cx.working.remove(&id) {
                        done(app, cx, result);
                    }
                });
            })
            .unwrap_or_else(|error| panic!("cannot start a thread for {name}: {error}"));
    }

    /// Runs `work` on a thread of its own; its result is the outcome.
    pub fn later<T: Clone + Send + 'static>(
        &mut self,
        name: &str,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> Later<A, T> {
        let outcome = Later::new();
        let known = outcome.clone();
        self.spawn(name, work, move |_, cx, result| known.settle(cx, result));
        outcome
    }

    /// Runs `task` as the next batch, once the changes of this one are drawn and before
    /// anything else is handled.
    pub fn next_turn(&mut self, task: impl FnOnce(&mut A, &mut Cx<A>) + 'static) {
        self.settled.push_back(Box::new(task));
    }

    /// Runs `task` once, `delay` from now.
    pub fn set_timeout(
        &mut self,
        delay: Duration,
        task: impl FnOnce(&mut A, &mut Cx<A>) + 'static,
    ) -> TimerId {
        let id = self.new_timer(TimerTask::Once(Box::new(task)));
        self.driver.set_timer(id, delay);
        id
    }

    /// Runs `task` every `every`, first that long from now.
    pub fn set_interval(
        &mut self,
        every: Duration,
        task: impl FnMut(&mut A, &mut Cx<A>) + 'static,
    ) -> TimerId {
        let id = self.new_timer(TimerTask::Every(Box::new(task)));
        self.driver.set_repeating_timer(id, every);
        id
    }

    fn new_timer(&mut self, task: TimerTask<A>) -> TimerId {
        let id = TimerId(self.next_timer);
        self.next_timer += 1;
        self.timers.insert(id, task);
        id
    }

    /// Removes a timer. One that fired or was removed before is ignored.
    pub fn clear_timer(&mut self, id: TimerId) {
        self.driver.cancel_timer(&id);
        self.timers.remove(&id);
    }

    /// Removes the timer held in `slot`, if any, and empties it.
    pub fn clear_timer_in(&mut self, slot: &mut Option<TimerId>) {
        if let Some(id) = slot.take() {
            self.clear_timer(id);
        }
    }

    /// Ends the application after this batch is drawn.
    pub fn exit(&mut self, code: u8) {
        self.exit.get_or_insert(Exit::Code(code));
    }

    /// Ends the application at once: what this batch changed is not drawn any more.
    pub fn exit_undrawn(&mut self, code: u8) {
        self.exit(code);
        self.undrawn = true;
    }

    /// Hands the terminal to another program while `work` runs on a thread of its own, then
    /// takes it back and runs `done`. The application goes on handling what else happens, but
    /// nothing is drawn.
    pub fn lend_terminal<T: Send + 'static>(
        &mut self,
        name: &str,
        work: impl FnOnce() -> T + Send + 'static,
        done: impl FnOnce(&mut A, &mut Cx<A>, T) + 'static,
    ) -> io::Result<()> {
        self.terminal.suspend()?;
        self.spawn(name, work, |app, cx, result| {
            let waiting = cx.terminal.resume(cx.now());
            done(app, cx, result);
            match waiting {
                Ok(batch) if batch.is_empty() => {}
                Ok(batch) => cx.next_turn(|app, cx| app.input(cx, batch)),
                // Without a terminal there is nothing left to do.
                Err(_) => cx.exit(HANGUP_EXIT_CODE),
            }
        });
        Ok(())
    }
}

/// Runs the application until it ends, then gives the terminal back. The application is told
/// that it ended also when the terminal failed, as that is when it saves.
pub fn run<A: Application>(app: &mut A, cx: &mut Cx<A>) -> io::Result<Exit> {
    let exit = run_until_exit(app, cx);
    let restored = cx.terminal.shut_down();
    // A test that ran out of work did not leave the application.
    if !matches!(exit, Ok(Exit::Idle)) {
        app.ended(cx);
    }
    restored.and(exit)
}

fn run_until_exit<A: Application>(app: &mut A, cx: &mut Cx<A>) -> io::Result<Exit> {
    let waiting = cx.terminal.start(cx.now())?;
    settle(app, cx, true);
    if !waiting.is_empty() {
        app.input(cx, waiting);
    }
    loop {
        if cx.undrawn {
            app.commit();
        } else {
            settle(app, cx, false);
        }
        if let Some(exit) = cx.exit.take() {
            return Ok(exit);
        }
        if let Some(task) = cx.settled.pop_front() {
            task(app, cx);
            continue;
        }
        let working = !cx.working.is_empty();
        if let LoopClock::Manual(clock) = cx.driver.clock_mut() {
            clock.set_work_under_way(working);
        }
        match cx.driver.next(cx.terminal.next_deadline()) {
            Event::Message(message) => handle(app, cx, message)?,
            Event::Timer(id) => fire(app, cx, id),
            Event::Deadline => terminal_deadline(app, cx)?,
            Event::Idle => cx.exit = Some(Exit::Idle),
        }
    }
}

/// Shows the changes of a batch: commits them, draws and runs effects until nothing changes
/// any more, and presents the result once.
fn settle<A: Application>(app: &mut A, cx: &mut Cx<A>, first: bool) {
    let mut changed = app.commit() || first;
    if !changed {
        return;
    }
    let mut rounds = 0;
    while changed && rounds < EFFECT_ROUNDS {
        app.draw(cx);
        app.effects(cx);
        changed = app.commit();
        rounds += 1;
    }
    debug_assert!(!changed, "an effect keeps changing what it depends on");
    app.present(cx);
}

fn handle<A: Application>(app: &mut A, cx: &mut Cx<A>, message: Message<A>) -> io::Result<()> {
    match message {
        Message::Task(task) => task(app, cx),
        Message::Input(bytes) if bytes.is_empty() => cx.exit(HANGUP_EXIT_CODE),
        Message::Input(bytes) => {
            let batch = cx.terminal.feed(&bytes, cx.now());
            deliver(app, cx, batch);
        }
        Message::Signal(Signal::Resize) => {
            let has_graphics = cx.terminal.graphics().is_some();
            let now = cx.now();
            if cx.terminal.resizes.notify(now, has_graphics) {
                resize_step(app, cx, ResizeStep::ApplySize)?;
            }
        }
        Message::Signal(Signal::Interrupt | Signal::Terminate) => cx.exit(SIGNAL_EXIT_CODE),
        Message::Signal(Signal::Hangup) => cx.exit(HANGUP_EXIT_CODE),
        Message::Signal(Signal::Continue) => {}
    }
    Ok(())
}

fn deliver<A: Application>(app: &mut A, cx: &mut Cx<A>, batch: (Vec<Delivery>, bool)) {
    let (batch, graphics) = batch;
    if graphics {
        app.graphics_changed(cx);
    }
    if !batch.is_empty() {
        app.input(cx, batch);
    }
}

fn fire<A: Application>(app: &mut A, cx: &mut Cx<A>, id: TimerId) {
    match cx.timers.remove(&id) {
        Some(TimerTask::Once(task)) => task(app, cx),
        Some(TimerTask::Every(mut task)) => {
            task(app, cx);
            // Unless the task removed its own timer.
            if cx.driver.timers().is_set(&id) {
                cx.timers.insert(id, TimerTask::Every(task));
            }
        }
        None => {}
    }
}

fn terminal_deadline<A: Application>(app: &mut A, cx: &mut Cx<A>) -> io::Result<()> {
    let now = cx.now();
    cx.terminal.flush(now)?;
    for step in cx.terminal.resizes.poll(now) {
        resize_step(app, cx, step)?;
    }
    // One timer is one batch; the next one, if also due, comes around again.
    if let Some(batch) = cx.terminal.poll_input(now) {
        deliver(app, cx, batch);
    }
    Ok(())
}

fn resize_step<A: Application>(app: &mut A, cx: &mut Cx<A>, step: ResizeStep) -> io::Result<()> {
    match step {
        ResizeStep::ApplySize => {
            let size = cx.terminal.size();
            app.resized(cx, size);
            Ok(())
        }
        ResizeStep::ProbeGraphics => cx.terminal.probe_graphics(true, cx.now()),
        ResizeStep::RefreshPlacements => cx.terminal.refresh_placements(),
    }
}

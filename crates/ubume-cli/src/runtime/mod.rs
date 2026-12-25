//! The machinery under the interactive application: the pieces that turn "wait for whatever
//! happens next" into one thread handling one event at a time.

pub mod driver;
pub mod effects;
pub mod event_loop;
pub mod focus;
pub mod input;
pub mod later;
pub mod screen;
pub mod state;
pub mod terminal;
pub mod timers;
